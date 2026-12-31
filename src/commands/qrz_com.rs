// QRZ.com Tauri 命令实现

use crate::qrz::{QRZComClient, QrzComAddressInfo};
use crate::security::{get_credential, save_credential};
use once_cell::sync::OnceCell;
use tauri::AppHandle;
use tokio::sync::Mutex;

/// 全局 QRZ.com 客户端实例
static QRZ_COM_CLIENT: OnceCell<Mutex<QRZComClient>> = OnceCell::new();

fn get_qrz_com_client(app: &AppHandle) -> Result<&'static Mutex<QRZComClient>, String> {
    QRZ_COM_CLIENT.get_or_try_init(|| Ok(Mutex::new(QRZComClient::new(app.clone()))))
}

async fn load_stored_credentials() -> Result<(String, String), String> {
    let username = get_credential("qsl-cardhub:qrz.com:username")
        .map_err(|e| format!("读取用户名失败: {}", e))?
        .ok_or_else(|| "未配置 QRZ.com 用户名，请在设置中保存凭据".to_string())?;

    let password = get_credential("qsl-cardhub:qrz.com:password")
        .map_err(|e| format!("读取密码失败: {}", e))?
        .ok_or_else(|| "未配置 QRZ.com 密码，请在设置中保存凭据".to_string())?;

    Ok((username, password))
}

/// 保存并登录 QRZ.com
#[tauri::command]
pub async fn qrz_com_save_and_login(
    app: AppHandle,
    username: String,
    password: String,
) -> Result<String, String> {
    save_credential("qsl-cardhub:qrz.com:username", &username)
        .map_err(|e| format!("保存用户名失败: {}", e))?;

    save_credential("qsl-cardhub:qrz.com:password", &password)
        .map_err(|e| format!("保存密码失败: {}", e))?;

    let client = get_qrz_com_client(&app)?;
    let client = client.lock().await;
    client
        .login(&username, &password)
        .await
        .map_err(|e| format!("登录失败: {}", e))?;

    client
        .save_session()
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    Ok("登录成功".to_string())
}

/// 加载 QRZ.com 凭据
#[tauri::command]
pub fn qrz_com_load_credentials() -> Result<serde_json::Value, String> {
    let username = get_credential("qsl-cardhub:qrz.com:username")
        .map_err(|e| format!("加载用户名失败: {}", e))?;

    let password = get_credential("qsl-cardhub:qrz.com:password")
        .map_err(|e| format!("加载密码失败: {}", e))?;

    Ok(serde_json::json!({
        "username": username,
        "password": password
    }))
}

/// 清除 QRZ.com 凭据
#[tauri::command]
pub async fn qrz_com_clear_credentials(app: AppHandle) -> Result<String, String> {
    let _ = crate::security::delete_credential("qsl-cardhub:qrz.com:username");
    let _ = crate::security::delete_credential("qsl-cardhub:qrz.com:password");
    let _ = crate::security::delete_credential("qsl-cardhub:qrz.com:session");

    if let Ok(client) = get_qrz_com_client(&app) {
        let client = client.lock().await;
        client.clear_session().await;
    }

    Ok("凭据已清除".to_string())
}

/// 查询 QRZ.com 呼号地址
#[tauri::command]
pub async fn qrz_com_query_callsign(
    app: AppHandle,
    callsign: String,
) -> Result<Option<QrzComAddressInfo>, String> {
    let (username, password) = load_stored_credentials().await?;

    let client = get_qrz_com_client(&app)?;
    let client = client.lock().await;

    if !client.check_login_status().await {
        log::info!("QRZ.com 会话未就绪，尝试使用已保存凭据登录");
        client
            .login(&username, &password)
            .await
            .map_err(|e| format!("自动登录失败: {}", e))?;
        client
            .save_session()
            .await
            .map_err(|e| format!("保存会话失败: {}", e))?;
    }

    let html = client
        .query_callsign_with_credentials(&callsign, &username, &password)
        .await
        .map_err(|e| format!("查询失败: {}", e))?;

    use crate::qrz::parse_qrz_com_page;
    parse_qrz_com_page(&html, &callsign).map_err(|e| format!("解析失败: {}", e))
}

/// 检查 QRZ.com 登录状态
#[tauri::command]
pub async fn qrz_com_check_login_status(app: AppHandle) -> bool {
    log::debug!("前端请求检查 QRZ.com 登录状态");

    if let Ok(client) = get_qrz_com_client(&app) {
        let client = client.lock().await;

        let is_valid = client.check_login_status().await;
        log::debug!("QRZ.com 会话有效性: {}", is_valid);

        if !is_valid {
            log::debug!("尝试从加密存储恢复 QRZ.com 会话元数据...");
            if client.load_session().await.is_ok() {
                let restored_valid = client.check_login_status().await;
                log::info!("QRZ.com 会话元数据恢复，Webview 有效性: {}", restored_valid);
                return restored_valid;
            }
        }

        is_valid
    } else {
        log::error!("无法获取 QRZ.com 客户端实例");
        false
    }
}

/// 测试 QRZ.com 连接
#[tauri::command]
pub async fn qrz_com_test_connection(app: AppHandle) -> Result<String, String> {
    let (username, password) = load_stored_credentials().await?;

    let client = get_qrz_com_client(&app)?;
    let client = client.lock().await;

    if !client.check_login_status().await {
        log::info!("QRZ.com 会话未就绪，使用保存的凭据登录");
        client
            .login(&username, &password)
            .await
            .map_err(|e| format!("重新登录失败: {}", e))?;

        client
            .save_session()
            .await
            .map_err(|e| format!("保存会话失败: {}", e))?;
    }

    let test_callsign = "BY1CRA";
    log::info!("正在查询 QRZ.com 测试呼号: {}", test_callsign);

    match client
        .query_callsign_with_credentials(test_callsign, &username, &password)
        .await
    {
        Ok(html) => {
            use crate::qrz::parse_qrz_com_page;
            match parse_qrz_com_page(&html, test_callsign) {
                Ok(Some(address_info)) => {
                    let mut result =
                        format!("测试成功！查询到呼号 {} 的地址信息：\n", test_callsign);
                    result.push_str(&format!("呼号: {} (qrz.com)\n", address_info.callsign));

                    if let Some(name) = &address_info.name {
                        result.push_str(&format!("姓名: {}\n", name));
                    }

                    if let Some(address) = &address_info.address {
                        result.push_str(&format!("地址: {}\n", address));
                    }

                    if let Some(updated) = &address_info.updated_at {
                        result.push_str(&format!("更新时间: {}", updated));
                    }

                    Ok(result)
                }
                Ok(None) => Err(format!(
                    "连接正常，但未找到测试呼号 {} 的地址信息",
                    test_callsign
                )),
                Err(e) => Err(format!("解析失败: {}", e)),
            }
        }
        Err(e) => Err(format!("查询失败: {}", e)),
    }
}
