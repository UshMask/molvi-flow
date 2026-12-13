//! Optional local Windows OCR; only invoked inside the bounded context helper.
#[cfg(windows)]
pub fn capture(handle: usize) -> anyhow::Result<String> {
    use windows::{
        Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
        Media::Ocr::OcrEngine,
        Storage::Streams::DataWriter,
    };
    use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
    unsafe {
        let hwnd = handle as windows_sys::Win32::Foundation::HWND;
        let mut rect = std::mem::zeroed();
        anyhow::ensure!(GetClientRect(hwnd, &mut rect) != 0, "Нет размеров окна");
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        anyhow::ensure!(
            width > 0
                && height > 0
                && width <= 4096
                && height <= 4096
                && (width as i64 * height as i64) <= 8_000_000,
            "Окно слишком велико или свёрнуто"
        );
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        anyhow::ensure!(!dc.is_null(), "Не удалось создать поверхность OCR");
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            dc,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            DeleteDC(dc);
            anyhow::bail!("Не удалось выделить буфер OCR");
        }
        let previous = SelectObject(dc, bitmap);
        // PrintWindow asks this HWND to render; it does not capture other desktop windows.
        let ok = windows_sys::Win32::Storage::Xps::PrintWindow(hwnd, dc, 1);
        let pixels = if ok != 0 {
            Some(
                std::slice::from_raw_parts(bits as *const u8, width as usize * height as usize * 4)
                    .to_vec(),
            )
        } else {
            None
        };
        SelectObject(dc, previous);
        DeleteObject(bitmap);
        DeleteDC(dc);
        let pixels =
            pixels.ok_or_else(|| anyhow::anyhow!("Приложение не предоставило изображение окна"))?;
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
        .ok()?;
        let outcome = (|| -> anyhow::Result<String> {
            let writer = DataWriter::new()?;
            writer.WriteBytes(&pixels)?;
            let image = SoftwareBitmap::CreateCopyFromBuffer(
                &writer.DetachBuffer()?,
                BitmapPixelFormat::Bgra8,
                width,
                height,
            )?;
            let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
            let result = engine.RecognizeAsync(&image)?.join()?;
            Ok(result.Text()?.to_string().chars().take(4096).collect())
        })();
        windows::Win32::System::Com::CoUninitialize();
        outcome
    }
}
#[cfg(not(windows))]
pub fn capture(_: usize) -> anyhow::Result<String> {
    anyhow::bail!("Локальный OCR доступен только в Windows")
}
