// PDF 渲染器
//
// 负责：
// - 将 PDF 渲染为位图
// - 转换为 1bpp 点阵
// - 生成 TSPL BITMAP 指令

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{GrayImage, DynamicImage};
use pdfium_render::prelude::*;
use std::io::Cursor;
use std::sync::OnceLock;

/// 获取当前平台的 pdfium 库目录名
fn get_platform_dir() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-arm64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        "unknown"
    }
}

/// 获取可执行文件所在目录
fn get_executable_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf()))
}

/// pdfium-render 0.9+ 的库绑定为进程级单例；仅缓存成功得到的实例，加载失败不缓存以便重试。
static PDFIUM: OnceLock<Pdfium> = OnceLock::new();

fn pdfium_search_paths() -> Vec<std::path::PathBuf> {
    let platform_dir = get_platform_dir();
    let mut search_paths: Vec<std::path::PathBuf> = Vec::new();

    // 1. 相对于可执行文件的 resources 目录（打包后的应用）
    if let Some(exe_dir) = get_executable_dir() {
        #[cfg(target_os = "macos")]
        {
            let resources_dir = exe_dir.join("../Resources/resources/pdfium").join(platform_dir);
            search_paths.push(resources_dir);
        }
        #[cfg(target_os = "windows")]
        {
            let resources_dir = exe_dir.join("resources/pdfium").join(platform_dir);
            search_paths.push(resources_dir);
        }
        let resources_dir = exe_dir.join("resources/pdfium").join(platform_dir);
        search_paths.push(resources_dir);
    }

    // 2. 开发环境：项目根目录的 resources
    search_paths.push(std::path::PathBuf::from(format!(
        "./resources/pdfium/{}",
        platform_dir
    )));
    search_paths.push(std::path::PathBuf::from(format!(
        "resources/pdfium/{}",
        platform_dir
    )));

    // 3. 系统路径
    #[cfg(target_os = "macos")]
    {
        search_paths.push(std::path::PathBuf::from("/usr/local/lib"));
        search_paths.push(std::path::PathBuf::from("/usr/lib"));
    }

    search_paths
}

/// 在全局 BINDINGS 已由其它路径初始化后，附着到已有绑定（与 `Pdfium::default` 的复用逻辑一致）
fn pdfium_with_existing_bindings() -> Result<Pdfium, String> {
    match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./")) {
        Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => Ok(Pdfium::default()),
        Ok(bindings) => Ok(Pdfium::new(bindings)),
        Err(PdfiumError::LoadLibraryError(_)) => match Pdfium::bind_to_system_library() {
            Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => Ok(Pdfium::default()),
            Ok(bindings) => Ok(Pdfium::new(bindings)),
            Err(e) => Err(format!("pdfium 库已初始化但无法附着: {e}")),
        },
        Err(e) => Err(format!("pdfium 库已初始化但无法附着: {e}")),
    }
}

fn try_initialize_pdfium() -> Result<Pdfium, String> {
    let platform_dir = get_platform_dir();
    log::info!("当前平台: {}", platform_dir);

    let search_paths = pdfium_search_paths();

    for path in &search_paths {
        let lib_path = Pdfium::pdfium_platform_library_name_at_path(path);
        log::info!("尝试加载 pdfium: {}", lib_path.display());

        match Pdfium::bind_to_library(&lib_path) {
            Ok(bindings) => {
                log::info!("成功加载 pdfium: {}", lib_path.display());
                return Ok(Pdfium::new(bindings));
            }
            Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => {
                return pdfium_with_existing_bindings();
            }
            Err(_) => continue,
        }
    }

    log::info!("尝试从系统默认路径加载 pdfium");
    match Pdfium::bind_to_system_library() {
        Ok(bindings) => Ok(Pdfium::new(bindings)),
        Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => pdfium_with_existing_bindings(),
        Err(e) => {
            let paths_tried = search_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "无法加载 pdfium 库: {e}。已尝试路径: {paths_tried}。请确保 pdfium 库已正确打包。"
            ))
        }
    }
}

/// 返回进程内复用的 Pdfium 实例（pdfium-render 0.9+ 绑定不可重复初始化）
fn get_pdfium() -> Result<&'static Pdfium> {
    if let Some(pdfium) = PDFIUM.get() {
        return Ok(pdfium);
    }

    let pdfium = try_initialize_pdfium().map_err(anyhow::Error::msg)?;

    if let Some(existing) = PDFIUM.get() {
        drop(pdfium);
        return Ok(existing);
    }

    Ok(PDFIUM.get_or_init(|| pdfium))
}

/// 面单尺寸配置
pub struct WaybillSize {
    /// 宽度（毫米）
    pub width_mm: f32,
    /// 高度（毫米）
    pub height_mm: f32,
    /// 打印机 DPI
    pub dpi: u32,
}

impl Default for WaybillSize {
    fn default() -> Self {
        Self {
            width_mm: 76.0,
            height_mm: 130.0,
            dpi: 203,
        }
    }
}

impl WaybillSize {
    /// 获取目标宽度（像素）
    pub fn width_pixels(&self) -> u32 {
        ((self.width_mm / 25.4) * self.dpi as f32) as u32
    }

    /// 获取目标高度（像素）
    pub fn height_pixels(&self) -> u32 {
        ((self.height_mm / 25.4) * self.dpi as f32) as u32
    }

    /// 获取每行字节数
    pub fn bytes_per_row(&self) -> usize {
        ((self.width_pixels() + 7) / 8) as usize
    }
}

/// PDF 渲染器
pub struct PdfRenderer {
    size: WaybillSize,
}

impl PdfRenderer {
    /// 创建新的渲染器
    pub fn new() -> Self {
        Self {
            size: WaybillSize::default(),
        }
    }

    /// 使用自定义尺寸创建渲染器
    pub fn with_size(size: WaybillSize) -> Self {
        Self { size }
    }

    /// 将 PDF 数据渲染为灰度位图
    pub fn render_pdf_to_grayscale(&self, pdf_data: &[u8]) -> Result<GrayImage> {
        log::info!("开始渲染 PDF，目标尺寸: {}x{} 像素",
            self.size.width_pixels(), self.size.height_pixels());

        let pdfium = get_pdfium()?;

        let document = pdfium
            .load_pdf_from_byte_slice(pdf_data, None)
            .context("加载 PDF 文档失败")?;

        let pages = document.pages();
        if pages.len() == 0 {
            bail!("PDF 文档没有页面");
        }

        let page = pages.get(0).context("获取 PDF 页面失败")?;

        let target_width = self.size.width_pixels() as i32;
        let target_height = self.size.height_pixels() as i32;

        log::debug!("渲染 PDF 页面到 {}x{}", target_width, target_height);

        // 渲染页面为位图
        let render_config = PdfRenderConfig::new()
            .set_target_width(target_width)
            .set_target_height(target_height)
            .render_form_data(true)
            .render_annotations(true);

        let bitmap = page
            .render_with_config(&render_config)
            .context("渲染 PDF 页面失败")?;

        // 转换为 image crate 的格式（pdfium-render 0.9+ 返回 Result）
        let image = bitmap
            .as_image()
            .context("将 PDF 位图转换为图像失败")?;

        // 转换为灰度图像
        let gray_image = image.to_luma8();

        log::info!("PDF 渲染完成，灰度图像尺寸: {}x{}",
            gray_image.width(), gray_image.height());

        Ok(gray_image)
    }

    /// 将 PDF 数据渲染为 PNG 预览图像（Base64 编码）
    ///
    /// # 参数
    /// - `pdf_data`: PDF 文件数据
    ///
    /// # 返回
    /// Base64 编码的 PNG 图像数据
    pub fn render_pdf_to_preview(&self, pdf_data: &[u8]) -> Result<String> {
        log::info!("渲染 PDF 预览图像");

        let pdfium = get_pdfium()?;

        let document = pdfium
            .load_pdf_from_byte_slice(pdf_data, None)
            .context("加载 PDF 文档失败")?;

        let pages = document.pages();
        if pages.len() == 0 {
            bail!("PDF 文档没有页面");
        }

        let page = pages.get(0).context("获取 PDF 页面失败")?;

        let target_width = self.size.width_pixels() as i32;
        let target_height = self.size.height_pixels() as i32;

        log::debug!("渲染 PDF 预览到 {}x{}", target_width, target_height);

        // 渲染页面为位图
        let render_config = PdfRenderConfig::new()
            .set_target_width(target_width)
            .set_target_height(target_height)
            .render_form_data(true)
            .render_annotations(true);

        let bitmap = page
            .render_with_config(&render_config)
            .context("渲染 PDF 页面失败")?;

        // 转换为 image crate 的格式（pdfium-render 0.9+ 返回 Result）
        let image = bitmap
            .as_image()
            .context("将 PDF 位图转换为图像失败")?;
        let dynamic_image = DynamicImage::ImageRgba8(image.to_rgba8());

        // 编码为 PNG
        let mut png_data = Vec::new();
        let mut cursor = Cursor::new(&mut png_data);
        dynamic_image
            .write_to(&mut cursor, image::ImageFormat::Png)
            .context("编码 PNG 失败")?;

        // Base64 编码
        let base64_data = STANDARD.encode(&png_data);

        log::info!("PDF 预览渲染完成，PNG 大小: {} 字节，Base64 大小: {} 字节",
            png_data.len(), base64_data.len());

        Ok(base64_data)
    }

    /// 将灰度图像二值化为 1bpp 点阵
    ///
    /// # 参数
    /// - `image`: 灰度图像
    /// - `threshold`: 二值化阈值（0-255，默认 128）
    ///
    /// # 返回
    /// 1bpp 点阵数据（MSB first）
    pub fn binarize(&self, image: &GrayImage, threshold: u8) -> Vec<u8> {
        let width = image.width();
        let height = image.height();
        let bytes_per_row = self.size.bytes_per_row();

        log::info!("二值化图像: {}x{}, 阈值: {}, 每行字节数: {}",
            width, height, threshold, bytes_per_row);

        let mut data = Vec::with_capacity(bytes_per_row * height as usize);

        for y in 0..height {
            // 初始化为 0xFF（全1 = 白色/不打印）
            // 这样 padding 位也是白色，不会打印出黑线
            let mut row_bytes = vec![0xFFu8; bytes_per_row];

            for x in 0..width {
                let pixel = image.get_pixel(x, y);
                let value = pixel.0[0];

                // TSPL BITMAP 格式：0 = 打印点（黑色），1 = 空白（白色）
                // 灰度值小于阈值为黑色（打印点），清除位为 0
                if value < threshold {
                    let byte_idx = (x / 8) as usize;
                    let bit_idx = 7 - (x % 8); // MSB first
                    if byte_idx < bytes_per_row {
                        row_bytes[byte_idx] &= !(1 << bit_idx); // 清除该位
                    }
                }
            }

            data.extend_from_slice(&row_bytes);
        }

        log::info!("二值化完成，数据大小: {} 字节", data.len());

        data
    }

    /// 生成 TSPL BITMAP 指令
    ///
    /// # 参数
    /// - `bitmap_data`: 1bpp 点阵数据
    ///
    /// # 返回
    /// TSPL 指令字节数组（包含二进制位图数据）
    pub fn generate_tspl(&self, bitmap_data: &[u8]) -> Vec<u8> {
        let width_bytes = self.size.bytes_per_row();
        let height = self.size.height_pixels();

        log::info!("生成 TSPL 指令: SIZE {} mm x {} mm, BITMAP {}x{}",
            self.size.width_mm, self.size.height_mm, width_bytes, height);

        let mut tspl: Vec<u8> = Vec::new();

        // 纸张配置（使用 \r\n 作为行尾符，TSPL 标准要求）
        tspl.extend_from_slice(format!("SIZE {} mm, {} mm\r\n", self.size.width_mm, self.size.height_mm).as_bytes());
        tspl.extend_from_slice(b"GAP 0 mm, 0 mm\r\n");
        // DIRECTION 1,0: 打印方向旋转 180 度，镜像关闭
        // 这是针对实际打印机硬件测试后确定的正确方向，确保面单正向出纸时内容朝向正确
        // DIRECTION 0 会导致面单内容上下颠倒
        tspl.extend_from_slice(b"DIRECTION 1,0\r\n");
        tspl.extend_from_slice(b"CLS\r\n");

        // BITMAP 指令
        // 格式: BITMAP x,y,width_bytes,height,mode,data
        // mode 0 = 覆盖模式
        tspl.extend_from_slice(format!("BITMAP 0,0,{},{},0,", width_bytes, height).as_bytes());

        // 添加二进制位图数据
        tspl.extend_from_slice(bitmap_data);

        // BITMAP 数据后需要换行以分隔下一条指令
        tspl.extend_from_slice(b"\r\n");

        // 打印指令
        tspl.extend_from_slice(b"PRINT 1,1\r\n");

        tspl
    }

    /// 完整流程：PDF -> TSPL
    ///
    /// # 参数
    /// - `pdf_data`: PDF 文件数据
    /// - `threshold`: 二值化阈值（默认 128）
    ///
    /// # 返回
    /// TSPL 指令字节数组（包含二进制位图数据）
    pub fn pdf_to_tspl(&self, pdf_data: &[u8], threshold: Option<u8>) -> Result<Vec<u8>> {
        let threshold = threshold.unwrap_or(128);

        // 1. 渲染 PDF 为灰度图像
        let gray_image = self.render_pdf_to_grayscale(pdf_data)?;

        // 2. 二值化为 1bpp 点阵
        let bitmap_data = self.binarize(&gray_image, threshold);

        // 3. 生成 TSPL 指令
        let tspl = self.generate_tspl(&bitmap_data);

        Ok(tspl)
    }

    /// 获取 TSPL 原始二进制数据（用于直接发送到打印机）
    #[deprecated(note = "直接使用 pdf_to_tspl，已返回 Vec<u8>")]
    pub fn pdf_to_tspl_bytes(&self, pdf_data: &[u8], threshold: Option<u8>) -> Result<Vec<u8>> {
        self.pdf_to_tspl(pdf_data, threshold)
    }
}

impl Default for PdfRenderer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use image::Luma;
    use super::*;


    #[test]
    fn test_bytes_per_row() {
        let size = WaybillSize::default();
        // 607 像素 / 8 = 75.875，向上取整 = 76 字节
        assert_eq!(size.bytes_per_row(), 76);
    }

    #[test]
    fn test_binarize_simple() {
        let renderer = PdfRenderer::new();

        // 创建一个简单的 8x8 灰度图像
        let mut image = GrayImage::new(8, 8);

        // 填充一些测试数据
        // 第一行：全黑（灰度值 0）
        for x in 0..8 {
            image.put_pixel(x, 0, Luma([0u8]));
        }
        // 第二行：全白（灰度值 255）
        for x in 0..8 {
            image.put_pixel(x, 1, Luma([255u8]));
        }

        let size = WaybillSize {
            width_mm: 2.0,
            height_mm: 2.0,
            dpi: 100, // 使得 8 像素 = 1 字节
        };
        let renderer = PdfRenderer::with_size(size);

        let data = renderer.binarize(&image, 128);

        // TSPL: 0 = 打印黑点，1 = 不打印（白色）
        // 第一行应该是 0x00（8 个黑点，所有位清零）
        assert_eq!(data[0], 0x00);
        // 第二行应该是 0xFF（8 个白点，所有位为1）
        assert_eq!(data[1], 0xFF);
    }

    /// pdfium-render 0.9+ 绑定只能初始化一次；连续调用应复用同一实例或同一错误。
    #[test]
    fn test_get_pdfium_repeated_calls() {
        let first = get_pdfium();
        let second = get_pdfium();
        match (&first, &second) {
            (Ok(a), Ok(b)) => assert!(std::ptr::eq(*a, *b)),
            (Err(_), Err(_)) => {}
            _ => panic!("连续 get_pdfium 应同时成功或同时失败"),
        }
    }
}
