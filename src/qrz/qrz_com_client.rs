// QRZ.com 客户端：通过隐藏 Webview 登录与查询（应对 Cloudflare）

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::AppHandle;
use tokio::sync::Mutex;

use super::qrz_com_webview;

/// QRZ.com 会话元数据（Webview Cookie 为实际会话载体；此项供 UI 与加密存储兼容）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QRZComSession {
    /// 兼容旧版：曾持久化的 xf_session（Webview 方案下不再依赖）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    xf_session: Option<String>,
    /// 最近一次确认登录成功的时间戳
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_login_timestamp: Option<u64>,
    /// 会话视为有效至（Unix 时间戳）
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at_timestamp: Option<u64>,
}

impl QRZComSession {
    pub fn new() -> Self {
        Self {
            xf_session: None,
            last_login_timestamp: None,
            expires_at_timestamp: None,
        }
    }

    pub fn is_valid(&self) -> bool {
        if let Some(expires_timestamp) = self.expires_at_timestamp {
            let now_timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            return now_timestamp < expires_timestamp;
        }
        false
    }

    fn mark_logged_in(&mut self) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .ok();
        self.last_login_timestamp = now;
        let expires_at = SystemTime::now() + Duration::from_secs(30 * 24 * 60 * 60);
        self.expires_at_timestamp = expires_at
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .ok();
        self.xf_session = Some("webview".to_string());
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

impl Default for QRZComSession {
    fn default() -> Self {
        Self::new()
    }
}

/// QRZ.com 客户端
pub struct QRZComClient {
    app: AppHandle,
    session: Arc<Mutex<QRZComSession>>,
    lookup_guard: Arc<Mutex<()>>,
}

impl QRZComClient {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            session: Arc::new(Mutex::new(QRZComSession::new())),
            lookup_guard: Arc::new(Mutex::new(())),
        }
    }

    /// Webview 登录并更新会话标记
    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        log::info!("正在通过 Webview 登录 QRZ.com（用户：{}）", username);
        if let Err(e) = qrz_com_webview::webview_login(&self.app, username, password).await {
            log::error!("QRZ.com Webview 登录未完成: {:#}", e);
            return Err(e);
        }

        let mut session = self.session.lock().await;
        session.mark_logged_in();
        log::info!("QRZ.com 登录流程完成");
        Ok(())
    }

    /// 查询呼号页面 HTML（串行化并发查询，自动处理未登录）
    pub async fn query_callsign_with_credentials(
        &self,
        callsign: &str,
        username: &str,
        password: &str,
    ) -> Result<String> {
        let _guard = self.lookup_guard.lock().await;

        let html =
            qrz_com_webview::webview_fetch_db_page(&self.app, callsign, username, password).await?;

        {
            let mut session = self.session.lock().await;
            session.mark_logged_in();
        }

        Ok(html)
    }

    pub async fn check_login_status(&self) -> bool {
        {
            let session = self.session.lock().await;
            if session.is_valid() {
                return true;
            }
        }

        match qrz_com_webview::webview_has_active_session(&self.app).await {
            Ok(true) => {
                let mut session = self.session.lock().await;
                session.mark_logged_in();
                drop(session);
                let _ = self.save_session().await;
                true
            }
            Ok(false) => false,
            Err(e) => {
                log::debug!("QRZ.com Webview 会话探测失败: {}", e);
                false
            }
        }
    }

    pub async fn clear_session(&self) {
        let mut session = self.session.lock().await;
        session.clear();
        if let Err(e) = qrz_com_webview::webview_clear_browsing_data(&self.app) {
            log::warn!("清除 QRZ.com Webview 浏览数据失败: {}", e);
        }
        log::info!("QRZ.com 会话与 Webview 浏览数据已清除");
    }

    pub async fn save_session(&self) -> Result<()> {
        let session = self.session.lock().await;
        let session_json = serde_json::to_string(&*session).context("序列化会话信息失败")?;
        crate::security::save_credential("qsl-cardhub:qrz.com:session", &session_json)
            .context("保存会话到加密存储失败")?;
        log::info!("✓ QRZ.com 会话元数据已保存");
        Ok(())
    }

    pub async fn load_session(&self) -> Result<()> {
        match crate::security::get_credential("qsl-cardhub:qrz.com:session") {
            Ok(Some(session_json)) => {
                let loaded_session: QRZComSession =
                    serde_json::from_str(&session_json).context("反序列化会话信息失败")?;
                if loaded_session.is_valid() {
                    let mut session = self.session.lock().await;
                    *session = loaded_session;
                    log::info!("✓ QRZ.com 会话元数据已从存储恢复");
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("存储的会话已过期"))
                }
            }
            Ok(None) => Err(anyhow::anyhow!("未找到已保存的会话")),
            Err(e) => Err(anyhow::anyhow!("加载会话失败: {}", e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_qrz_com_session_validity() {
        let mut session = QRZComSession::new();
        assert!(!session.is_valid());
        session.mark_logged_in();
        assert!(session.is_valid());
    }
}
