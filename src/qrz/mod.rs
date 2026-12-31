// QRZ.cn 模块
pub mod qrz_cn_client;
pub mod qrz_cn_parser;

// QRZ.com 模块
pub mod qrz_com_client;
pub mod qrz_com_parser;
pub mod qrz_com_webview;

// QRZ.herbertgao.me 模块
pub mod qrz_herbertgao_client;

// 导出 QRZ.cn 类型和函数
pub use qrz_cn_client::QRZCnClient;
pub use qrz_cn_parser::{QrzCnAddressInfo, parse_qrz_cn_page};

// 导出 QRZ.com 类型和函数
pub use qrz_com_client::QRZComClient;
pub use qrz_com_parser::{QrzComAddressInfo, parse_qrz_com_page};

// 导出 QRZ.herbertgao.me 类型和函数
pub use qrz_herbertgao_client::{HerbertgaoAddressInfo, query_callsign as query_herbertgao};
