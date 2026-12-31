//! QRZ.com 隐藏 Webview 抓取：绕过 Cloudflare，在真实浏览器上下文中登录与查询。

use anyhow::{Context, Result, anyhow};
use once_cell::sync::OnceCell;
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const WEBVIEW_LABEL: &str = "qrz_com_hidden";

const BASE_URL: &str = "https://www.qrz.com";
const LOGIN_URL: &str = "https://www.qrz.com/login";
const LOGOUT_URL: &str = "https://www.qrz.com/logout";
const PAGE_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const TITLE_RESULT_PREFIX: &str = "__QSL_QRZ_COM__:";
/// WebKit 等对 `document.title` 长度限制严格；超出后 URI 会被截断导致 JSON 解析失败。
const EVAL_TITLE_URI_MAX: usize = 480;
/// 从 sessionStorage 分片读回时单片原始字符数（须为 title 内 JSON 包装后仍低于 `EVAL_TITLE_URI_MAX`）。
const EVAL_BLOB_SLICE_CHARS: usize = 200;
const MAX_LOGIN_FETCH_ATTEMPTS: u8 = 3;

static DOC_TITLE_RESULT: OnceCell<Arc<Mutex<Option<String>>>> = OnceCell::new();
static EVAL_SEQ_COUNTER: AtomicU64 = AtomicU64::new(0);
static CHALLENGE_UI_SHOWN: AtomicBool = AtomicBool::new(false);

const OTP_INPUT_SELECTOR: &str = r#"input[autocomplete="one-time-code"], input[name="2fcode"], input[name*="2fcode" i], input[id*="2fcode" i], input[name*="otp" i], input[name*="2fa" i]"#;

fn doc_title_slot() -> Arc<Mutex<Option<String>>> {
    DOC_TITLE_RESULT
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .clone()
}

#[derive(Debug, Deserialize)]
struct ProbeResult {
    ok: Option<bool>,
    html: Option<String>,
    pending: Option<String>,
    captcha: Option<bool>,
    needs_user: Option<bool>,
    login_failed: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct EvalPayload {
    seq: u64,
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct LoginStepResult {
    status: String,
    captcha: Option<bool>,
    needs_user: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
}

fn login_failure_message(step: &LoginStepResult, fallback: &str) -> String {
    step.reason
        .as_ref()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// 确保隐藏 Webview 存在（Cookie 由系统 WebView 持久化，同一 label 复用会话）。
pub fn ensure_hidden_webview(app: &AppHandle) -> Result<WebviewWindow> {
    if let Some(win) = app.get_webview_window(WEBVIEW_LABEL) {
        return Ok(win);
    }

    let title_slot = doc_title_slot();
    let win = WebviewWindowBuilder::new(
        app,
        WEBVIEW_LABEL,
        WebviewUrl::External(
            tauri::Url::parse("about:blank").map_err(|e| anyhow!("无效的空页面 URL: {}", e))?,
        ),
    )
    .title("QRZ.com")
    .visible(false)
    .skip_taskbar(true)
    .inner_size(1024.0, 768.0)
    .on_document_title_changed(move |_win, title| {
        if title.starts_with(TITLE_RESULT_PREFIX) {
            if let Ok(mut guard) = title_slot.lock() {
                *guard = Some(title);
            }
        }
    })
    .build()
    .context("无法创建 QRZ.com 隐藏 Webview")?;

    Ok(win)
}

/// 清除 Webview Cookie / 站点数据（清除凭据时调用）。
pub fn webview_clear_browsing_data(app: &AppHandle) -> Result<()> {
    let win = ensure_hidden_webview(app)?;
    win.clear_all_browsing_data()
        .context("清除 QRZ.com Webview 浏览数据失败")?;
    let _ = win.hide();
    if let Ok(mut guard) = doc_title_slot().lock() {
        *guard = None;
    }
    CHALLENGE_UI_SHOWN.store(false, Ordering::SeqCst);
    Ok(())
}

fn clear_challenge_ui_markers(win: &WebviewWindow) {
    CHALLENGE_UI_SHOWN.store(false, Ordering::SeqCst);
    let _ = win.eval(r#"try { sessionStorage.removeItem('qsl_qrz_awaiting_user'); } catch (e) {}"#);
}

#[derive(Debug)]
enum EvalDecodeError {
    StaleSequence,
    Other(anyhow::Error),
}

fn payload_data_as_json_string(payload: &EvalPayload) -> String {
    if payload.data.is_string() {
        return payload.data.as_str().unwrap_or("").to_string();
    }
    payload.data.to_string()
}

pub(crate) fn eval_payload_exceeds_title_limit(encoded_len: usize) -> bool {
    encoded_len > EVAL_TITLE_URI_MAX
}

pub(crate) fn blob_chunk_count(total_len: usize, chunk_size: usize) -> usize {
    total_len.div_ceil(chunk_size)
}

fn decode_eval_payload(
    encoded_title: &str,
    expected_seq: u64,
) -> Result<EvalPayload, EvalDecodeError> {
    let encoded = encoded_title
        .strip_prefix(TITLE_RESULT_PREFIX)
        .ok_or_else(|| EvalDecodeError::Other(anyhow!("无效的 Webview 结果标题")))?;
    let decoded = urlencoding::decode(encoded)
        .map_err(|e| EvalDecodeError::Other(anyhow!("解码 Webview 结果失败: {}", e)))?;
    let payload: EvalPayload = serde_json::from_str(&decoded)
        .map_err(|e| EvalDecodeError::Other(anyhow!("解析 Webview 结果 JSON 失败: {}", e)))?;
    if payload.seq != expected_seq {
        return Err(EvalDecodeError::StaleSequence);
    }
    Ok(payload)
}

fn fetch_blob_payload(
    win: &WebviewWindow,
    expected_seq: u64,
    store_key: &str,
    encoded_len: usize,
) -> Result<String, EvalDecodeError> {
    let mut encoded = String::with_capacity(encoded_len);
    let mut offset = 0usize;
    while offset < encoded_len {
        let end = (offset + EVAL_BLOB_SLICE_CHARS).min(encoded_len);
        let expr = format!(
            "(() => sessionStorage.getItem({store_key:?})?.substring({offset}, {end}) ?? '')()"
        );
        let chunk = eval_json_blocking(win, &expr).map_err(EvalDecodeError::Other)?;
        if chunk.len() != end - offset {
            return Err(EvalDecodeError::Other(anyhow!(
                "读取 Webview 大块结果不完整（期望 {} 字节，得到 {}）",
                end - offset,
                chunk.len()
            )));
        }
        encoded.push_str(&chunk);
        offset = end;
    }
    let _ = win.eval(format!(
        "try {{ sessionStorage.removeItem({store_key:?}); }} catch (e) {{}}"
    ));

    let decoded = urlencoding::decode(&encoded)
        .map_err(|e| EvalDecodeError::Other(anyhow!("解码 Webview 大块结果失败: {}", e)))?;
    let payload: EvalPayload = serde_json::from_str(&decoded)
        .map_err(|e| EvalDecodeError::Other(anyhow!("解析 Webview 大块结果 JSON 失败: {}", e)))?;
    if payload.seq != expected_seq {
        return Err(EvalDecodeError::StaleSequence);
    }
    Ok(payload_data_as_json_string(&payload))
}

fn materialize_eval_result(
    win: &WebviewWindow,
    payload: EvalPayload,
    expected_seq: u64,
) -> Result<String, EvalDecodeError> {
    if let Some(store_key) = payload.data.get("qsl_blob_key").and_then(|v| v.as_str()) {
        let encoded_len = payload
            .data
            .get("len")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| EvalDecodeError::Other(anyhow!("缺少 Webview 大块结果长度")))?
            as usize;
        return fetch_blob_payload(win, expected_seq, store_key, encoded_len);
    }
    Ok(payload_data_as_json_string(&payload))
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// 通过 `document.title` + `on_document_title_changed` 取回 JSON。
fn eval_json_blocking(win: &WebviewWindow, expression: &str) -> Result<String> {
    let slot = doc_title_slot();
    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    }
    let expected_seq = EVAL_SEQ_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = win.set_title("QRZ.com");

    let script = format!(
        r#"try {{
  const v = ({expression});
  const seq = {expected_seq};
  const prefix = {prefix:?};
  const maxLen = {max_len};
  document.title = 'QRZ.com';
  const json = JSON.stringify({{ seq, data: v }});
  const encoded = encodeURIComponent(json);
  if (encoded.length <= maxLen) {{
    document.title = prefix + encoded;
  }} else {{
    const storeKey = 'qsl_qrz_blob_' + seq;
    try {{
      sessionStorage.setItem(storeKey, encoded);
      const meta = encodeURIComponent(
        JSON.stringify({{ seq, data: {{ qsl_blob_key: storeKey, len: encoded.length }} }})
      );
      document.title = prefix + meta;
    }} catch (storeErr) {{
      const errPayload = encodeURIComponent(
        JSON.stringify({{ seq, data: {{ error: 'blob_store_failed:' + String(storeErr) }} }})
      );
      document.title = prefix + errPayload;
    }}
  }}
}} catch (e) {{
  const seq = {expected_seq};
  document.title = 'QRZ.com';
  const payload = encodeURIComponent(JSON.stringify({{ seq, data: {{ error: String(e) }} }}));
  document.title = {prefix:?} + payload;
}}"#,
        prefix = TITLE_RESULT_PREFIX,
        max_len = EVAL_TITLE_URI_MAX
    );
    win.eval(script).context("Webview eval 失败")?;

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let title = slot.lock().ok().and_then(|g| g.clone());
        if let Some(encoded_title) = title {
            if encoded_title.starts_with(TITLE_RESULT_PREFIX) {
                match decode_eval_payload(&encoded_title, expected_seq)
                    .and_then(|payload| materialize_eval_result(win, payload, expected_seq))
                {
                    Ok(decoded) => {
                        if let Ok(mut guard) = slot.lock() {
                            *guard = None;
                        }
                        let _ = win.set_title("QRZ.com");
                        return Ok(decoded);
                    }
                    Err(EvalDecodeError::StaleSequence) => {
                        if let Ok(mut guard) = slot.lock() {
                            if guard.as_deref() == Some(encoded_title.as_str()) {
                                *guard = None;
                            }
                        }
                    }
                    Err(EvalDecodeError::Other(e)) => return Err(e),
                }
            }
        }
        thread::sleep(Duration::from_millis(80));
    }
    Err(anyhow!("等待 Webview JavaScript 结果超时"))
}

async fn eval_json_async(win: WebviewWindow, expression: String) -> Result<String> {
    tauri::async_runtime::spawn_blocking(move || eval_json_blocking(&win, &expression))
        .await
        .context("eval 任务中断")?
}

fn active_user_challenge_probe_js() -> String {
    format!(
        r#"
(() => {{
  const bodyText = (document.body && document.body.innerText) || '';
  const visible = (el) => !!(el && !el.disabled && el.offsetParent !== null);
  const turnstileResp = document.querySelector('input[name="cf-turnstile-response"]');
  const turnstileWidget = document.querySelector('.cf-turnstile, #challenge-form');
  const emptyTurnstile = turnstileResp && String(turnstileResp.value || '') === '';
  const interactiveCaptcha = !!(
    (visible(turnstileWidget) || emptyTurnstile)
    && /verify you are human|complete the security check/i.test(bodyText)
  );
  const otpInput = document.querySelector({otp_selector});
  return {{ awaiting_user: interactiveCaptcha || visible(otpInput) }};
}})()
"#,
        otp_selector =
            serde_json::to_string(OTP_INPUT_SELECTOR).unwrap_or_else(|_| "\"\"".to_string())
    )
}

async fn page_awaiting_user_interaction(win: &WebviewWindow) -> Result<bool> {
    #[derive(Deserialize)]
    struct AwaitingProbe {
        awaiting_user: bool,
    }
    let raw = eval_json_async(win.clone(), active_user_challenge_probe_js()).await?;
    let probe: AwaitingProbe = serde_json::from_str(&raw).unwrap_or(AwaitingProbe {
        awaiting_user: false,
    });
    Ok(probe.awaiting_user)
}

const LOGIN_PAGE_READY_JS: &str = r#"
(() => ({
  ready: document.readyState === 'complete',
  cloudflare: /just a moment|checking your browser/i.test(
    (document.body && document.body.innerText) || ''
  ),
}))()
"#;

async fn wait_for_login_page_ready(win: &WebviewWindow) -> Result<()> {
    #[derive(Deserialize)]
    struct ReadyProbe {
        ready: bool,
        cloudflare: bool,
    }

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let raw = eval_json_async(win.clone(), LOGIN_PAGE_READY_JS.to_string()).await?;
        let probe: ReadyProbe = serde_json::from_str(&raw).unwrap_or(ReadyProbe {
            ready: false,
            cloudflare: true,
        });
        if probe.ready && !probe.cloudflare {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(anyhow!("等待 QRZ.com 登录页加载完成超时"))
}

/// 打开干净的登录页（带 nonce 查询参数，避免 `navigate` 同 URL 跳过与 `reload` 丢弃验证进度）。
async fn navigate_login_fresh(win: &WebviewWindow) -> Result<()> {
    if win.is_visible().unwrap_or(false) || CHALLENGE_UI_SHOWN.load(Ordering::SeqCst) {
        if page_awaiting_user_interaction(win).await? {
            return handle_interactive_challenge(win);
        }
        clear_challenge_ui_markers(win);
        let _ = win.hide();
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let fresh_url = format!("{LOGIN_URL}?_qsl={nonce}");
    let parsed = Url::parse(&fresh_url).with_context(|| format!("无效 URL: {fresh_url}"))?;
    win.navigate(parsed).context("导航至 QRZ.com 登录页失败")?;
    wait_for_login_page_ready(win).await
}

async fn navigate(win: &WebviewWindow, url: &str) -> Result<()> {
    let parsed = Url::parse(url).with_context(|| format!("无效 URL: {}", url))?;
    if win.url().ok().as_ref() == Some(&parsed) {
        return Ok(());
    }

    if win.is_visible().unwrap_or(false) || CHALLENGE_UI_SHOWN.load(Ordering::SeqCst) {
        if page_awaiting_user_interaction(win).await? {
            return handle_interactive_challenge(win);
        }
        clear_challenge_ui_markers(win);
        let _ = win.hide();
    }

    win.navigate(parsed).context("Webview 导航失败")?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    Ok(())
}

const SESSION_PROBE_JS: &str = r#"
(() => ({
  logged_in: document.cookie.includes('xf_session=') && location.hostname.includes('qrz.com')
}))()
"#;

/// 不跳转登录页，仅在当前 Webview 上下文中探测是否仍有 QRZ 会话 Cookie。
pub async fn webview_has_active_session(app: &AppHandle) -> Result<bool> {
    let win = ensure_hidden_webview(app)?;
    if win.is_visible().unwrap_or(false) {
        // 用户可能正在当前页完成验证，仅就地探测 Cookie。
    } else {
        let on_qrz = win
            .url()
            .ok()
            .map(|u| u.host_str().map(|h| h.contains("qrz.com")).unwrap_or(false))
            .unwrap_or(false);
        if !on_qrz {
            navigate(&win, BASE_URL).await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    let raw = eval_json_async(win, SESSION_PROBE_JS.to_string()).await?;
    #[derive(Deserialize)]
    struct SessionProbe {
        logged_in: bool,
    }
    let probe: SessionProbe =
        serde_json::from_str(&raw).unwrap_or(SessionProbe { logged_in: false });
    Ok(probe.logged_in)
}

async fn reset_login_flags(win: &WebviewWindow) -> Result<()> {
    win.eval(
        r#"try {
  sessionStorage.removeItem('qsl_qrz_user_sent');
  sessionStorage.removeItem('qsl_qrz_pass_sent');
} catch (e) {}"#,
    )
    .context("重置登录状态失败")?;
    Ok(())
}

fn probe_callsign_page_js() -> &'static str {
    r#"
(() => {
  try {
    const bodyText = (document.body && document.body.innerText) || '';
    if (/just a moment|checking your browser/i.test(bodyText)) {
      return { pending: 'cloudflare' };
    }
    const interactiveCaptcha = !!(
      document.querySelector('.cf-turnstile, #challenge-form, input[name="cf-turnstile-response"]')
      && /verify you are human|complete the security check/i.test(bodyText)
    );
    if (interactiveCaptcha) return { captcha: true };

    const callsignEl = document.querySelector('span.csignm.hamcall, span.hamcall.csignm');
    if (callsignEl && callsignEl.textContent.trim()) {
      const html = document.documentElement.outerHTML;
      return { ok: true, html: html.substring(0, 800000) };
    }

    if (location.pathname.includes('/login') || /log in to qrz/i.test(bodyText)) {
      return { pending: 'login' };
    }

    if (location.pathname.startsWith('/db/') && document.readyState === 'complete') {
      const errHeading = document.querySelector(
        '#content h2, main h1, .blockMessage, .errorPanel'
      );
      if (
        errHeading
        && /callsign.*not found|not found in database|does not exist|invalid callsign/i.test(
          errHeading.innerText || ''
        )
      ) {
        const html = document.documentElement.outerHTML;
        return { ok: true, html: html.substring(0, 800000) };
      }
    }

    return { pending: 'loading' };
  } catch (e) {
    return { pending: 'error' };
  }
})()
"#
}

/// 生成登录页单步驱动脚本（供 Webview `eval`；单元测试校验步骤顺序与可见性判断）。
pub(crate) fn login_step_js(username_json: &str, password_json: &str) -> String {
    let otp_selector =
        serde_json::to_string(OTP_INPUT_SELECTOR).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"
(() => {{
  try {{
    const user = {username_json};
    const pass = {password_json};
    const bodyText = (document.body && document.body.innerText) || '';
    if (/just a moment|checking your browser/i.test(bodyText)) {{
      return {{ status: 'cloudflare' }};
    }}
    const visible = (el) => !!(el && !el.disabled && el.offsetParent !== null);
    const otpInput = document.querySelector({otp_selector});
    if (visible(otpInput)) {{
      return {{ status: 'needs_user', needs_user: true }};
    }}
    const turnstileResp = document.querySelector('input[name="cf-turnstile-response"]');
    const turnstileWidget = document.querySelector('.cf-turnstile, #challenge-form');
    const emptyTurnstile = turnstileResp && String(turnstileResp.value || '') === '';
    const interactiveCaptcha = !!(
      (visible(turnstileWidget) || emptyTurnstile)
      && /verify you are human|complete the security check/i.test(bodyText)
    );
    if (interactiveCaptcha) return {{ status: 'captcha', captcha: true }};

    if (document.cookie.includes('xf_session=') && !location.pathname.includes('/login')) {{
      return {{ status: 'logged_in' }};
    }}

    const userInput = document.querySelector(
      'input[name="username"], input[name="callsign"], input#username, input[type="email"]'
    );
    const passInput = document.querySelector('input[type="password"]:not([disabled])');
    const visibleSubmit = () =>
      Array.from(
        document.querySelectorAll(
          'button[type="submit"], input[type="submit"], button.login, form button, button'
        )
      ).find((el) => visible(el) && !el.disabled);

    if (userInput && visible(userInput) && sessionStorage.getItem('qsl_qrz_user_sent') !== '1') {{
      userInput.focus();
      userInput.value = user;
      userInput.dispatchEvent(new Event('input', {{ bubbles: true }}));
      userInput.dispatchEvent(new Event('change', {{ bubbles: true }}));
      const buttons = Array.from(document.querySelectorAll('button'));
      const nextBtn = buttons.find(
        (b) => visible(b) && /next|continue|下一步/i.test((b.innerText || '').trim())
      );
      const submit = nextBtn || visibleSubmit();
      if (submit) {{
        sessionStorage.setItem('qsl_qrz_user_sent', '1');
        submit.click();
        return {{ status: 'username_submitted' }};
      }}
      return {{ status: 'username_ready' }};
    }}

    if (passInput && visible(passInput) && sessionStorage.getItem('qsl_qrz_pass_sent') !== '1') {{
      passInput.focus();
      passInput.value = pass;
      passInput.dispatchEvent(new Event('input', {{ bubbles: true }}));
      passInput.dispatchEvent(new Event('change', {{ bubbles: true }}));
      const buttons = Array.from(document.querySelectorAll('button'));
      const signInBtn = buttons.find(
        (b) =>
          visible(b)
          && /sign in|log in|登录/i.test((b.innerText || '').trim())
      );
      const submit = signInBtn || visibleSubmit();
      if (submit) {{
        sessionStorage.setItem('qsl_qrz_pass_sent', '1');
        submit.click();
        return {{ status: 'password_submitted' }};
      }}
      return {{ status: 'password_ready' }};
    }}

    const userSent = sessionStorage.getItem('qsl_qrz_user_sent') === '1';
    const passSent = sessionStorage.getItem('qsl_qrz_pass_sent') === '1';
    if (userSent || passSent) {{
      const loginErrorMatch = bodyText.match(
        /the username you entered is not valid|incorrect|invalid credentials|login failed|错误|失败/i
      );
      if (loginErrorMatch) {{
        sessionStorage.removeItem('qsl_qrz_user_sent');
        sessionStorage.removeItem('qsl_qrz_pass_sent');
        return {{ status: 'login_failed', reason: loginErrorMatch[0] }};
      }}
    }}

    return {{ status: 'waiting' }};
  }} catch (e) {{
    return {{ status: 'error', reason: String(e) }};
  }}
}})()
"#,
        otp_selector = otp_selector
    )
}

fn handle_interactive_challenge(win: &WebviewWindow) -> Result<()> {
    log::warn!("QRZ.com 需要人工完成验证，正在显示 Webview");
    CHALLENGE_UI_SHOWN.store(true, Ordering::SeqCst);
    let _ =
        win.eval(r#"try { sessionStorage.setItem('qsl_qrz_awaiting_user', '1'); } catch (e) {}"#);
    let _ = win.show();
    let _ = win.set_focus();
    Err(anyhow!(
        "QRZ.com 需要人机验证或两步验证。请在弹出的浏览器窗口中完成验证后，回到本应用重试查询。"
    ))
}

async fn wait_for_probe<F>(win: WebviewWindow, mut on_probe: F) -> Result<ProbeResult>
where
    F: FnMut(ProbeResult) -> Result<Option<ProbeResult>>,
{
    let started = Instant::now();
    loop {
        if started.elapsed() > PAGE_TIMEOUT {
            return Err(anyhow!(
                "等待 QRZ.com 页面超时（{} 秒）",
                PAGE_TIMEOUT.as_secs()
            ));
        }

        let raw = eval_json_async(win.clone(), probe_callsign_page_js().to_string()).await?;
        let probe: ProbeResult = serde_json::from_str(&raw).unwrap_or(ProbeResult {
            ok: None,
            html: None,
            pending: Some("parse_error".to_string()),
            captcha: None,
            needs_user: None,
            login_failed: None,
        });

        if let Some(done) = on_probe(probe)? {
            return Ok(done);
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 在隐藏 Webview 中完成多步登录（凭据仅注入到 Webview JS，不写入日志）。
pub async fn webview_login(app: &AppHandle, username: &str, password: &str) -> Result<()> {
    let win = ensure_hidden_webview(app)?;

    if page_awaiting_user_interaction(&win).await? {
        return handle_interactive_challenge(&win);
    }

    let resume_after_user_challenge =
        win.is_visible().unwrap_or(false) || CHALLENGE_UI_SHOWN.load(Ordering::SeqCst);
    if resume_after_user_challenge {
        log::debug!("QRZ.com 登录在现有 Webview 页面继续（保留刚完成的人机/2FA 上下文）");
    } else {
        navigate_login_fresh(&win).await?;
    }
    reset_login_flags(&win).await?;

    let user_js = js_string(username);
    let pass_js = js_string(password);
    let login_js = login_step_js(&user_js, &pass_js);

    let started = Instant::now();
    let mut cooldown_until = Instant::now();
    let mut last_status = "init".to_string();
    loop {
        if started.elapsed() > PAGE_TIMEOUT {
            log::error!(
                "QRZ.com 登录超时（{} 秒），最后步骤状态: {}",
                PAGE_TIMEOUT.as_secs(),
                last_status
            );
            return Err(anyhow!(
                "登录超时（{} 秒），最后步骤: {}",
                PAGE_TIMEOUT.as_secs(),
                last_status
            ));
        }
        if Instant::now() < cooldown_until {
            tokio::time::sleep(POLL_INTERVAL).await;
            continue;
        }

        let raw = eval_json_async(win.clone(), login_js.clone()).await?;
        let step: LoginStepResult = serde_json::from_str(&raw).unwrap_or(LoginStepResult {
            status: "waiting".to_string(),
            captcha: None,
            needs_user: None,
            reason: Some(format!("无法解析登录步骤 JSON: {raw}")),
        });

        if step.status != last_status {
            log::debug!("QRZ.com 登录步骤: {}", step.status);
            last_status = step.status.clone();
        }

        if step.captcha == Some(true) || step.status == "captcha" {
            return handle_interactive_challenge(&win);
        }
        if step.needs_user == Some(true) || step.status == "needs_user" {
            return handle_interactive_challenge(&win);
        }
        if step.status == "login_failed" {
            let msg = login_failure_message(&step, "登录页返回失败，请检查呼号与密码是否正确");
            log::warn!("QRZ.com 登录被拒绝: {}", msg);
            return Err(anyhow!(msg));
        }
        if step.status == "error" {
            let msg = login_failure_message(&step, "登录页脚本执行错误");
            log::error!("QRZ.com 登录步骤错误: {}", msg);
            return Err(anyhow!(msg));
        }
        if step.status == "logged_in" {
            log::info!("QRZ.com Webview 登录成功");
            clear_challenge_ui_markers(&win);
            let _ = win.hide();
            return Ok(());
        }
        if step.status == "username_submitted" || step.status == "password_submitted" {
            cooldown_until = Instant::now() + Duration::from_secs(2);
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 抓取 `/db/<callsign>` 页面 HTML；必要时自动登录。
pub async fn webview_fetch_db_page(
    app: &AppHandle,
    callsign: &str,
    username: &str,
    password: &str,
) -> Result<String> {
    webview_fetch_db_page_with_attempt(app, callsign, username, password, 0).await
}

async fn webview_fetch_db_page_with_attempt(
    app: &AppHandle,
    callsign: &str,
    username: &str,
    password: &str,
    attempt: u8,
) -> Result<String> {
    if attempt >= MAX_LOGIN_FETCH_ATTEMPTS {
        return Err(anyhow!(
            "QRZ.com 查询失败：登录后仍无法打开呼号页面，请稍后重试"
        ));
    }

    let win = ensure_hidden_webview(app)?;
    let url = format!("{}/db/{}", BASE_URL, urlencoding::encode(callsign));
    navigate(&win, &url).await?;

    let win_probe = win.clone();
    let result = wait_for_probe(win_probe, |probe| {
        if probe.captcha == Some(true) || probe.needs_user == Some(true) {
            return handle_interactive_challenge(&win).map(|_| None);
        }
        if probe.ok == Some(true) {
            return Ok(Some(probe));
        }
        if probe.pending.as_deref() == Some("login") {
            return Err(anyhow!("NEED_LOGIN"));
        }
        Ok(None)
    })
    .await;

    let html = match result {
        Ok(probe) => probe.html.ok_or_else(|| anyhow!("页面 HTML 为空"))?,
        Err(e) if e.to_string() == "NEED_LOGIN" => {
            webview_login(app, username, password).await?;
            return Box::pin(webview_fetch_db_page_with_attempt(
                app,
                callsign,
                username,
                password,
                attempt + 1,
            ))
            .await;
        }
        Err(e) => return Err(e),
    };

    clear_challenge_ui_markers(&win);
    let _ = win.hide();
    Ok(html)
}

/// 尝试注销并清除站点数据（供换账号前可选调用）。
pub async fn webview_logout(app: &AppHandle) -> Result<()> {
    if let Some(win) = app.get_webview_window(WEBVIEW_LABEL) {
        let _ = navigate(&win, LOGOUT_URL).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    webview_clear_browsing_data(app)
}

#[cfg(test)]
mod login_step_tests {
    use super::login_step_js;

    /// 在生成脚本中定位某段逻辑的起始下标（用于断言步骤顺序）。
    fn section_start(script: &str, needle: &str) -> usize {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("登录脚本缺少预期片段: {needle}"))
    }

    #[test]
    fn login_step_submits_username_before_password() {
        let script = login_step_js(&"\"W1TEST\"".to_string(), &"\"secret\"".to_string());
        let user_pos = section_start(&script, "username_submitted");
        let pass_pos = section_start(&script, "password_submitted");
        assert!(
            user_pos < pass_pos,
            "应先处理可见呼号步骤，再处理可见密码步骤"
        );
    }

    #[test]
    fn login_step_requires_visible_password_field() {
        let script = login_step_js(&"\"W1TEST\"".to_string(), &"\"secret\"".to_string());
        assert!(
            script.contains("passInput && visible(passInput)"),
            "密码提交必须等待密码框可见"
        );
        assert!(
            script.contains("userInput && visible(userInput)"),
            "呼号提交必须等待呼号框可见"
        );
    }

    #[test]
    fn login_step_only_clicks_visible_submit_controls() {
        let script = login_step_js(&"\"W1TEST\"".to_string(), &"\"secret\"".to_string());
        assert!(
            script.contains("visibleSubmit"),
            "应通过 visibleSubmit 仅点击可见提交控件"
        );
        assert!(
            script.contains("(b) => visible(b) && /next|continue"),
            "Next 按钮也应先检查可见性"
        );
    }

    #[test]
    fn login_step_clears_flags_on_page_login_error() {
        let script = login_step_js(&"\"W1TEST\"".to_string(), &"\"secret\"".to_string());
        assert!(
            script.contains("the username you entered is not valid"),
            "应识别 QRZ 呼号无效提示"
        );
        assert!(
            script.contains("sessionStorage.removeItem('qsl_qrz_pass_sent')"),
            "登录错误时应清除 pass_sent 避免卡死"
        );
        let user_submit = section_start(&script, "username_submitted");
        let error_check = section_start(&script, "const userSent = sessionStorage");
        assert!(
            user_submit < error_check,
            "应在尝试提交凭据后再根据页面错误判定失败，避免残留文案阻挡重试"
        );
        assert!(
            script.contains("if (userSent || passSent)"),
            "仅在本轮已提交呼号或密码后才匹配登录失败文案"
        );
    }
}

#[cfg(test)]
mod eval_transport_tests {
    use super::{
        EVAL_BLOB_SLICE_CHARS, EVAL_TITLE_URI_MAX, blob_chunk_count,
        eval_payload_exceeds_title_limit,
    };

    #[test]
    fn large_html_probe_payload_should_use_blob_transport() {
        let huge_html = "<div>".to_string() + &"x".repeat(50_000) + "</div>";
        let inner = serde_json::json!({ "ok": true, "html": huge_html });
        let wrapper = serde_json::json!({ "seq": 42u64, "data": inner });
        let wrapper_json = wrapper.to_string();
        let encoded = urlencoding::encode(wrapper_json.as_str());
        assert!(
            eval_payload_exceeds_title_limit(encoded.len()),
            "呼号页 HTML 编码后应超过 title 安全长度"
        );
        assert!(
            blob_chunk_count(encoded.len(), EVAL_BLOB_SLICE_CHARS) > 1,
            "应分多片从 sessionStorage 读回"
        );
    }

    #[test]
    fn small_probe_payload_fits_title_channel() {
        let inner = serde_json::json!({ "pending": "loading" });
        let wrapper = serde_json::json!({ "seq": 1u64, "data": inner });
        let wrapper_json = wrapper.to_string();
        let encoded = urlencoding::encode(wrapper_json.as_str());
        assert!(
            !eval_payload_exceeds_title_limit(encoded.len()),
            "小结果应仍能走单次 title 回传"
        );
        assert_eq!(blob_chunk_count(encoded.len(), EVAL_BLOB_SLICE_CHARS), 1);
    }

    #[test]
    fn eval_transport_constants_are_conservative() {
        assert!(EVAL_TITLE_URI_MAX >= 200);
        assert!(EVAL_BLOB_SLICE_CHARS < EVAL_TITLE_URI_MAX);
    }
}
