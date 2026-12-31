// QRZ.cn 客户端实现

/// 官网已下线网页查询，统一提示文案（勿在日志中输出用户密码）
pub const QRZ_CN_WEB_UNAVAILABLE_MSG: &str = "QRZ·中国（qrz.cn）已迁移至微信小程序，官网不再提供网页查询接口（原 /my/、/call/ 等已停用）。\
本应用仍会保留并导出您本地已缓存的 qrz.cn 地址；如需新数据请使用微信小程序或手动录入。\
详情见 https://www.qrz.cn/";

use anyhow::{Context, Result};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

use super::qrz_cn_parser::QrzCnAddressInfo;

// 用于递归 async 函数的 Future 类型
type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// QRZ.cn 会话信息（持久化存储）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QRZCnSession {
    /// CFID Cookie
    cfid: Option<String>,
    /// CFTOKEN Cookie
    cftoken: Option<String>,
    /// 用户名
    username: Option<String>,
    /// 密码（URL 编码后）
    password: Option<String>,
    /// Cookie 过期时间（30天后，存储为 Unix 时间戳）
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at_timestamp: Option<u64>,
}

impl QRZCnSession {
    /// 创建新的会话
    pub fn new() -> Self {
        Self {
            cfid: None,
            cftoken: None,
            username: None,
            password: None,
            expires_at_timestamp: None,
        }
    }

    /// 检查会话是否有效
    pub fn is_valid(&self) -> bool {
        if let (Some(cfid), Some(cftoken), Some(expires_timestamp)) =
            (&self.cfid, &self.cftoken, self.expires_at_timestamp)
        {
            // 检查是否过期
            let now_timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);

            let is_valid = now_timestamp < expires_timestamp;
            log::debug!(
                "QRZ.cn 会话有效性检查: CFID={}, CFTOKEN={}, 过期时间={}, 当前时间={}, 有效={}",
                &cfid[..cfid.len().min(8)],
                &cftoken[..cftoken.len().min(8)],
                expires_timestamp,
                now_timestamp,
                is_valid
            );
            return is_valid;
        }
        log::debug!("QRZ.cn 会话无效: 缺少 CFID 或 CFTOKEN");
        false
    }

    /// 更新会话信息
    fn update(&mut self, cfid: String, cftoken: String, username: String, password: String) {
        self.cfid = Some(cfid);
        self.cftoken = Some(cftoken);

        // URL 编码用户名和密码（使用 NON_ALPHANUMERIC 编码所有特殊字符，包括减号）
        let encoded_username = utf8_percent_encode(&username, NON_ALPHANUMERIC).to_string();
        let encoded_password = utf8_percent_encode(&password, NON_ALPHANUMERIC).to_string();

        self.username = Some(encoded_username);
        self.password = Some(encoded_password);

        // 设置过期时间为 30 天后
        let expires_at = SystemTime::now() + Duration::from_secs(30 * 24 * 60 * 60);
        self.expires_at_timestamp = expires_at
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .ok();
    }

    /// 获取 Cookie 字符串
    pub fn get_cookie_string(&self) -> Option<String> {
        if let (Some(cfid), Some(cftoken), Some(username), Some(password)) =
            (&self.cfid, &self.cftoken, &self.username, &self.password)
        {
            // 构造完整的 Cookie 字符串，包含所有必需的字段
            Some(format!(
                "CFID={}; CFTOKEN={}; USER={}; PASSWD={}; PASSWORD={}; HB_NICKNAME={}",
                cfid, cftoken, username, password, password, username
            ))
        } else {
            None
        }
    }
}

impl Default for QRZCnSession {
    fn default() -> Self {
        Self::new()
    }
}

/// QRZ.cn 客户端配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QRZCnConfig {
    /// 用户名
    pub username: String,
}

/// QRZ.cn 客户端（网页查询已停用，仅保留会话/凭据兼容）
pub struct QRZCnClient {
    /// 会话信息（仅内存，用于识别历史登录态）
    session: Arc<Mutex<QRZCnSession>>,
}

impl QRZCnClient {
    /// 创建新的客户端
    pub fn new() -> Result<Self> {
        let session = QRZCnSession::new();

        Ok(Self {
            session: Arc::new(Mutex::new(session)),
        })
    }

    /// 登录 QRZ.cn
    ///
    /// # 参数
    /// * `username` - 用户名
    /// * `password` - 密码
    pub async fn login(&self, username: &str, password: &str) -> Result<()> {
        let _ = (username, password);
        log::warn!("QRZ.cn 网页登录已停用");
        Err(anyhow::anyhow!(QRZ_CN_WEB_UNAVAILABLE_MSG))
    }

    /// 查询呼号地址
    ///
    /// # 参数
    /// * `callsign` - 呼号
    ///
    /// # 返回
    /// 地址信息，如果未找到则返回 None
    pub async fn query_callsign(&self, callsign: &str) -> Result<Option<QrzCnAddressInfo>> {
        self.query_callsign_with_retry(callsign, 0).await
    }

    /// 查询呼号地址（带重试计数）
    ///
    /// # 参数
    /// * `callsign` - 呼号
    /// * `retry_count` - 当前重试次数
    ///
    /// # 返回
    /// 地址信息，如果未找到则返回 None
    fn query_callsign_with_retry<'a>(
        &'a self,
        callsign: &'a str,
        retry_count: u8,
    ) -> BoxFuture<'a, Result<Option<QrzCnAddressInfo>>> {
        let _ = retry_count;
        Box::pin(async move {
            let _ = callsign;
            Err(anyhow::anyhow!(QRZ_CN_WEB_UNAVAILABLE_MSG))
        })
    }

    /// 检查会话是否有效
    pub async fn is_session_valid(&self) -> bool {
        let session = self.session.lock().await;
        session.is_valid()
    }

    /// 清除会话
    pub async fn clear_session(&self) {
        let mut session = self.session.lock().await;
        *session = QRZCnSession::new();
        log::info!("QRZ.cn 会话已清除");
    }

    /// 保存会话到加密存储
    pub async fn save_session(&self) -> Result<()> {
        let session = self.session.lock().await;

        log::debug!("准备保存会话: 有效={}", session.is_valid());

        let session_json = serde_json::to_string(&*session).context("序列化会话信息失败")?;

        log::debug!("会话 JSON 长度: {} 字节", session_json.len());

        crate::security::save_credential("qsl-cardhub:qrz:session", &session_json)
            .context("保存会话到加密存储失败")?;

        log::info!("✓ QRZ.cn 会话已成功保存到加密存储");
        Ok(())
    }

    /// 从加密存储加载会话
    pub async fn load_session(&self) -> Result<()> {
        log::debug!("正在尝试从加密存储加载会话...");

        match crate::security::get_credential("qsl-cardhub:qrz:session") {
            Ok(Some(session_json)) => {
                log::debug!("找到保存的会话，JSON 长度: {} 字节", session_json.len());

                let loaded_session: QRZCnSession =
                    serde_json::from_str(&session_json).context("反序列化会话信息失败")?;

                log::debug!("会话反序列化成功");

                // 检查加载的会话是否仍然有效
                if loaded_session.is_valid() {
                    let mut session = self.session.lock().await;
                    *session = loaded_session;
                    log::info!("✓ QRZ.cn 会话已从存储成功恢复");
                    Ok(())
                } else {
                    log::warn!("存储的 QRZ.cn 会话已过期");
                    Err(anyhow::anyhow!("存储的会话已过期"))
                }
            }
            Ok(None) => {
                log::debug!("加密存储中未找到已保存的 QRZ.cn 会话");
                Err(anyhow::anyhow!("未找到已保存的会话"))
            }
            Err(e) => {
                log::warn!("从加密存储加载 QRZ.cn 会话失败: {}", e);
                Err(anyhow::anyhow!("加载会话失败: {}", e))
            }
        }
    }
}

impl Default for QRZCnClient {
    fn default() -> Self {
        Self::new().expect("无法创建 QRZ 客户端")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_validity() {
        let mut session = QRZCnSession::new();
        assert!(!session.is_valid());

        session.update(
            "123456".to_string(),
            "abcdef".to_string(),
            "testuser".to_string(),
            "testpass".to_string(),
        );
        assert!(session.is_valid());
    }

    #[test]
    fn test_client_creation() {
        let client = QRZCnClient::new();
        assert!(client.is_ok());
    }

    #[tokio::test]
    async fn test_web_query_unavailable() {
        let client = QRZCnClient::new().expect("创建客户端失败");
        let err = client
            .query_callsign("BY1CRA")
            .await
            .expect_err("应返回停用提示");
        assert!(err.to_string().contains("微信小程序"));
    }
}
