//! QRZ.com 隐藏 Webview 抓取：绕过 Cloudflare，在真实浏览器上下文中登录与查询。

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const WEBVIEW_LABEL: &str = "qrz_com_hidden";

const BASE_URL: &str = "https://www.qrz.com";
const LOGIN_URL: &str = "https://www.qrz.com/login";
const PAGE_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const TITLE_RESULT_PREFIX: &str = "__QSL_QRZ_COM__:";

#[derive(Debug, Deserialize)]
struct ProbeResult {
    ok: Option<bool>,
    html: Option<String>,
    not_found: Option<bool>,
    pending: Option<String>,
    captcha: Option<bool>,
    login_failed: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct LoginStepResult {
    status: String,
    captcha: Option<bool>,
}

/// 确保隐藏 Webview 存在（Cookie 由系统 WebView 持久化，同一 label 复用会话）。
pub fn ensure_hidden_webview(app: &AppHandle) -> Result<WebviewWindow> {
    if let Some(win) = app.get_webview_window(WEBVIEW_LABEL) {
        return Ok(win);
    }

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
    .build()
    .context("无法创建 QRZ.com 隐藏 Webview")?;

    Ok(win)
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// 通过临时改写 `document.title` 取回 JSON（Tauri 2.9 `eval` 无返回值回调）。
fn eval_json_blocking(win: &WebviewWindow, expression: &str) -> Result<String> {
    let script = format!(
        r#"try {{
  const v = ({expression});
  document.title = {prefix:?} + encodeURIComponent(JSON.stringify(v));
}} catch (e) {{
  document.title = {prefix:?} + encodeURIComponent(JSON.stringify({{ error: String(e) }}));
}}"#,
        prefix = TITLE_RESULT_PREFIX
    );
    win.eval(script).context("Webview eval 失败")?;

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let title = win.title().unwrap_or_default();
        if let Some(encoded) = title.strip_prefix(TITLE_RESULT_PREFIX) {
            let decoded = urlencoding::decode(encoded)
                .map_err(|e| anyhow!("解码 Webview 结果失败: {}", e))?;
            return Ok(decoded.into_owned());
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

async fn navigate(win: &WebviewWindow, url: &str) -> Result<()> {
    let parsed = Url::parse(url).with_context(|| format!("无效 URL: {}", url))?;
    win.navigate(parsed).context("Webview 导航失败")?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    Ok(())
}

fn probe_callsign_page_js() -> &'static str {
    r#"
(() => {
  try {
    const bodyText = (document.body && document.body.innerText) || '';
    const hasCaptcha = !!(document.querySelector('#challenge-form, .cf-turnstile, iframe[src*="challenges.cloudflare"], input[name="cf-turnstile-response"]')
      || /verify you are human|just a moment|checking your browser|enable javascript and cookies/i.test(bodyText));
    if (hasCaptcha) return { captcha: true };

    const callsignEl = document.querySelector('span.csignm.hamcall, span.hamcall.csignm');
    if (callsignEl && callsignEl.textContent.trim()) {
      const html = document.documentElement.outerHTML;
      return { ok: true, html: html.substring(0, 800000) };
    }

    if (/not found|does not exist|no results/i.test(bodyText)) {
      return { not_found: true };
    }

    if (location.pathname.includes('/login') || /log in to qrz/i.test(bodyText)) {
      return { pending: 'login' };
    }

    if (/just a moment|checking your browser/i.test(bodyText)) {
      return { pending: 'cloudflare' };
    }

    return { pending: 'loading' };
  } catch (e) {
    return { pending: 'error', login_failed: true };
  }
})()
"#
}

fn login_step_js(username_json: &str, password_json: &str) -> String {
    format!(
        r#"
(() => {{
  try {{
    const user = {username_json};
    const pass = {password_json};
    const bodyText = (document.body && document.body.innerText) || '';
    const hasCaptcha = !!(document.querySelector('#challenge-form, .cf-turnstile, iframe[src*="challenges.cloudflare"], input[name="cf-turnstile-response"]')
      || /verify you are human|complete the security check/i.test(bodyText));
    if (hasCaptcha) return {{ status: 'captcha', captcha: true }};

    const passInput = document.querySelector('input[type="password"]:not([disabled])');
    if (passInput) {{
      passInput.focus();
      passInput.value = pass;
      passInput.dispatchEvent(new Event('input', {{ bubbles: true }}));
      passInput.dispatchEvent(new Event('change', {{ bubbles: true }}));
      const submit = document.querySelector('button[type="submit"], input[type="submit"], button.login, form button');
      if (submit) {{
        submit.click();
        return {{ status: 'password_submitted' }};
      }}
      return {{ status: 'password_ready' }};
    }}

    const userInput = document.querySelector(
      'input[name="username"], input[name="callsign"], input#username, input[type="email"], input[type="text"]'
    );
    if (userInput) {{
      userInput.focus();
      userInput.value = user;
      userInput.dispatchEvent(new Event('input', {{ bubbles: true }}));
      userInput.dispatchEvent(new Event('change', {{ bubbles: true }}));
      const buttons = Array.from(document.querySelectorAll('button'));
      const nextBtn = buttons.find(b => /next|continue|下一步/i.test((b.innerText || '').trim()));
      const submit = nextBtn || document.querySelector('button[type="submit"], input[type="submit"]');
      if (submit) {{
        submit.click();
        return {{ status: 'username_submitted' }};
      }}
      return {{ status: 'username_ready' }};
    }}

    if (/incorrect|invalid|failed|错误|失败/i.test(bodyText)) {{
      return {{ status: 'login_failed', login_failed: true }};
    }}

    return {{ status: 'waiting' }};
  }} catch (e) {{
    return {{ status: 'error' }};
  }}
}})()
"#
    )
}

fn logged_in_probe_js() -> &'static str {
    r#"
(() => {
  try {
    const onLogin = location.pathname.includes('/login');
    if (onLogin) return { logged_in: false };
    if (document.cookie.includes('xf_session=')) return { logged_in: true };
    if (document.querySelector('a[href*="/my/"], .p-navgroup--member')) return { logged_in: true };
    return { logged_in: false };
  } catch (e) {
    return { logged_in: false };
  }
})()
"#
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
            not_found: None,
            pending: Some("parse_error".to_string()),
            captcha: None,
            login_failed: None,
        });

        if let Some(done) = on_probe(probe)? {
            return Ok(done);
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn handle_captcha(win: &WebviewWindow) -> Result<()> {
    log::warn!("QRZ.com 需要人机验证或两步验证，正在显示 Webview 供用户操作");
    let _ = win.show();
    let _ = win.set_focus();
    Err(anyhow!(
        "QRZ.com 需要人机验证或两步验证。请在弹出的浏览器窗口中完成验证后，回到本应用重试查询。"
    ))
}

/// 在隐藏 Webview 中完成多步登录（凭据仅注入到 Webview JS，不写入日志）。
pub async fn webview_login(app: &AppHandle, username: &str, password: &str) -> Result<()> {
    let win = ensure_hidden_webview(app)?;
    navigate(&win, LOGIN_URL).await?;

    let user_js = js_string(username);
    let pass_js = js_string(password);
    let login_js = login_step_js(&user_js, &pass_js);

    let started = Instant::now();
    loop {
        if started.elapsed() > PAGE_TIMEOUT {
            return Err(anyhow!("QRZ.com 登录超时"));
        }

        let raw = eval_json_async(win.clone(), login_js.clone()).await?;
        let step: LoginStepResult = serde_json::from_str(&raw).unwrap_or(LoginStepResult {
            status: "waiting".to_string(),
            captcha: None,
        });

        if step.captcha == Some(true) || step.status == "captcha" {
            return handle_captcha(&win);
        }

        if step.status == "login_failed" {
            return Err(anyhow!("QRZ.com 登录失败，请检查呼号与密码是否正确"));
        }

        let logged_raw = eval_json_async(win.clone(), logged_in_probe_js().to_string()).await?;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&logged_raw) {
            if v.get("logged_in").and_then(|x| x.as_bool()) == Some(true) {
                log::info!("QRZ.com Webview 登录成功");
                let _ = win.hide();
                return Ok(());
            }
        }

        if step.status == "password_submitted" {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 检查 Webview 内是否已登录（基于 Cookie / DOM，非 xf_session 文件）。
pub async fn webview_check_logged_in(app: &AppHandle) -> bool {
    let Ok(win) = ensure_hidden_webview(app) else {
        return false;
    };
    if navigate(&win, BASE_URL).await.is_err() {
        return false;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let Ok(raw) = eval_json_async(win, logged_in_probe_js().to_string()).await else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("logged_in").and_then(|x| x.as_bool()))
        .unwrap_or(false)
}

/// 抓取 `/db/<callsign>` 页面 HTML；必要时自动登录。
pub async fn webview_fetch_db_page(
    app: &AppHandle,
    callsign: &str,
    username: &str,
    password: &str,
) -> Result<String> {
    let win = ensure_hidden_webview(app)?;
    let url = format!("{}/db/{}", BASE_URL, urlencoding::encode(callsign));

    navigate(&win, &url).await?;

    let win_probe = win.clone();
    let result = wait_for_probe(win_probe, |probe| {
        if probe.captcha == Some(true) {
            return handle_captcha(&win).map(|_| None);
        }
        if probe.not_found == Some(true) {
            return Ok(Some(ProbeResult {
                ok: Some(false),
                html: None,
                not_found: Some(true),
                pending: None,
                captcha: None,
                login_failed: None,
            }));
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
        Ok(probe) if probe.not_found == Some(true) => {
            return Err(anyhow!("呼号未找到"));
        }
        Ok(probe) => probe.html.ok_or_else(|| anyhow!("页面 HTML 为空"))?,
        Err(e) if e.to_string() == "NEED_LOGIN" => {
            webview_login(app, username, password).await?;
            return Box::pin(webview_fetch_db_page(app, callsign, username, password)).await;
        }
        Err(e) => return Err(e),
    };

    let _ = win.hide();
    Ok(html)
}
