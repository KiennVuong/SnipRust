use std::ptr;

use image::{RgbaImage, imageops::FilterType};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    core::HSTRING,
};
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

#[derive(Clone, Debug)]
pub struct OcrWord {
    pub text: String,
    /// Bounding box in original image pixel coordinates: [min_x, min_y, max_x, max_y]
    pub rect: [f32; 4],
}

#[derive(Clone, Debug)]
pub struct OcrLine {
    pub text: String,
    /// Bounding box in original image pixel coordinates: [min_x, min_y, max_x, max_y]
    pub rect: [f32; 4],
    /// Sampled background RGBA around this line for clean Google Lens overlay patching
    pub bg_color: [u8; 4],
    pub words: Vec<OcrWord>,
}

#[derive(Clone, Debug)]
pub struct OcrOutput {
    pub lines: Vec<OcrLine>,
    pub full_text: String,
    pub language_tag: String,
}

#[derive(Clone, Debug)]
pub struct TranslateOutput {
    pub full_translated: String,
    /// Per-line translations aligned 1:1 with `OcrOutput::lines`
    pub line_translations: Vec<String>,
    pub detected_lang: Option<String>,
    pub target_lang: String,
}

pub const TARGET_LANGS: &[(&str, &str)] = &[
    ("vi", "Tiếng Việt"),
    ("en", "Tiếng Anh"),
    ("ja", "Tiếng Nhật"),
    ("zh-CN", "Tiếng Trung"),
    ("ko", "Tiếng Hàn"),
];

/// List Windows built-in OCR languages currently installed on this PC.
pub fn available_ocr_languages() -> Vec<(String, String)> {
    let Ok(list) = OcrEngine::AvailableRecognizerLanguages() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let count = list.Size().unwrap_or(0);
    for i in 0..count {
        if let Ok(lang) = list.GetAt(i) {
            let tag = lang.LanguageTag().map(|s| s.to_string()).unwrap_or_default();
            let name = lang.DisplayName().map(|s| s.to_string()).unwrap_or_else(|_| tag.clone());
            if !tag.is_empty() {
                out.push((tag, name));
            }
        }
    }
    out
}

/// Run Windows native WinRT OCR on an RGBA screenshot (or optional crop `[x0, y0, x1, y1]`)
/// and return lines + word bounding boxes in original image pixel coordinates.
pub fn recognize_image(
    img: &RgbaImage,
    preferred_lang: Option<&str>,
    region: Option<[u32; 4]>,
) -> Result<OcrOutput, String> {
    let engine = create_ocr_engine(preferred_lang)?;
    let lang_tag = engine
        .RecognizerLanguage()
        .and_then(|l| l.LanguageTag())
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "auto".to_string());

    let (full_w, full_h) = img.dimensions();
    if full_w == 0 || full_h == 0 {
        return Err("Ảnh rỗng, không thể nhận diện chữ.".into());
    }

    let (offset_x, offset_y, sub_img): (f32, f32, std::borrow::Cow<'_, RgbaImage>) =
        if let Some([rx0, ry0, rx1, ry1]) = region {
            let x0 = rx0.min(full_w.saturating_sub(1));
            let y0 = ry0.min(full_h.saturating_sub(1));
            let x1 = rx1.min(full_w).max(x0 + 1);
            let y1 = ry1.min(full_h).max(y0 + 1);
            let cropped = image::imageops::crop_imm(img, x0, y0, x1 - x0, y1 - y0).to_image();
            (x0 as f32, y0 as f32, std::borrow::Cow::Owned(cropped))
        } else {
            (0.0, 0.0, std::borrow::Cow::Borrowed(img))
        };

    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096).max(256);
    let (orig_w, orig_h) = sub_img.dimensions();

    // Upscale screenshots before Windows OCR so small 11-13px UI fonts are recognized reliably.
    let (ocr_img, inv_scale): (std::borrow::Cow<'_, RgbaImage>, f32) =
        if orig_w <= 600 && orig_h <= 400 && orig_w * 3 <= max_dim && orig_h * 3 <= max_dim {
            let up = image::imageops::resize(sub_img.as_ref(), orig_w * 3, orig_h * 3, FilterType::CatmullRom);
            (std::borrow::Cow::Owned(up), 1.0 / 3.0)
        } else if orig_w <= 2560 && orig_h <= 1600 && orig_w * 2 <= max_dim && orig_h * 2 <= max_dim {
            let filter = if orig_w <= 1200 {
                FilterType::CatmullRom
            } else {
                FilterType::Triangle
            };
            let up = image::imageops::resize(sub_img.as_ref(), orig_w * 2, orig_h * 2, filter);
            (std::borrow::Cow::Owned(up), 0.5)
        } else if orig_w > max_dim || orig_h > max_dim {
            let ratio = (max_dim as f32 / orig_w as f32).min(max_dim as f32 / orig_h as f32);
            let nw = ((orig_w as f32 * ratio).floor() as u32).max(1);
            let nh = ((orig_h as f32 * ratio).floor() as u32).max(1);
            let down = image::imageops::resize(sub_img.as_ref(), nw, nh, FilterType::Triangle);
            (std::borrow::Cow::Owned(down), orig_w as f32 / nw as f32)
        } else {
            (sub_img, 1.0)
        };

    let (w, h) = ocr_img.dimensions();
    let writer = DataWriter::new().map_err(|e| format!("Lỗi khởi tạo OCR buffer: {e}"))?;
    writer
        .WriteBytes(ocr_img.as_raw())
        .map_err(|e| format!("Lỗi ghi dữ liệu ảnh vào OCR: {e}"))?;
    let ibuf = writer
        .DetachBuffer()
        .map_err(|e| format!("Lỗi tạo IBuffer cho OCR: {e}"))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuf,
        BitmapPixelFormat::Rgba8,
        w as i32,
        h as i32,
    )
    .map_err(|e| format!("Lỗi tạo SoftwareBitmap: {e}"))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("Lỗi gọi Windows OCR: {e}"))?
        .get()
        .map_err(|e| format!("Windows OCR thất bại: {e}"))?;

    // Windows OCR returns BoundingRect in deskewed coordinates when TextAngle != 0.
    // Rotate corners clockwise by +TextAngle around the OCR bitmap center to recover true image coords.
    let angle_deg = result
        .TextAngle()
        .ok()
        .and_then(|r| r.Value().ok())
        .unwrap_or(0.0) as f32;
    let ocr_cx = w as f32 * 0.5;
    let ocr_cy = h as f32 * 0.5;

    let win_lines = result
        .Lines()
        .map_err(|e| format!("Không đọc được danh sách dòng OCR: {e}"))?;

    let mut lines = Vec::new();
    let mut full_lines = Vec::new();

    for i in 0..win_lines.Size().unwrap_or(0) {
        let Ok(line) = win_lines.GetAt(i) else {
            continue;
        };
        let line_text = line.Text().map(|s| s.to_string()).unwrap_or_default();
        let trimmed = line_text.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }

        let mut words = Vec::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        if let Ok(win_words) = line.Words() {
            for j in 0..win_words.Size().unwrap_or(0) {
                if let Ok(word) = win_words.GetAt(j) {
                    let wt = word.Text().map(|s| s.to_string()).unwrap_or_default();
                    if let Ok(r) = word.BoundingRect() {
                        let [bx0, by0, bx1, by1] = unrotate_ocr_rect(
                            r.X,
                            r.Y,
                            r.Width,
                            r.Height,
                            ocr_cx,
                            ocr_cy,
                            angle_deg,
                        );
                        let wx0 = (offset_x + bx0 * inv_scale).clamp(0.0, full_w as f32);
                        let wy0 = (offset_y + by0 * inv_scale).clamp(0.0, full_h as f32);
                        let wx1 = (offset_x + bx1 * inv_scale).clamp(0.0, full_w as f32);
                        let wy1 = (offset_y + by1 * inv_scale).clamp(0.0, full_h as f32);
                        min_x = min_x.min(wx0);
                        min_y = min_y.min(wy0);
                        max_x = max_x.max(wx1);
                        max_y = max_y.max(wy1);
                        words.push(OcrWord {
                            text: wt,
                            rect: [wx0, wy0, wx1, wy1],
                        });
                    }
                }
            }
        }

        if !min_x.is_finite() {
            continue;
        }

        let rect = [min_x, min_y, max_x, max_y];
        let bg_color = sample_border_bg_color(img, rect);
        full_lines.push(trimmed.clone());
        lines.push(OcrLine {
            text: trimmed,
            rect,
            bg_color,
            words,
        });
    }

    Ok(OcrOutput {
        full_text: full_lines.join("\n"),
        lines,
        language_tag: lang_tag,
    })
}

/// Map a WinRT OCR `BoundingRect` from deskewed OCR space back to original bitmap space.
pub fn unrotate_ocr_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
    angle_deg: f32,
) -> [f32; 4] {
    if angle_deg.abs() < 0.05 {
        return [x, y, x + w, y + h];
    }
    let (sin_a, cos_a) = angle_deg.to_radians().sin_cos();
    let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (px, py) in corners {
        let dx = px - cx;
        let dy = py - cy;
        let rx = cx + dx * cos_a - dy * sin_a;
        let ry = cy + dx * sin_a + dy * cos_a;
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx);
        max_y = max_y.max(ry);
    }
    [min_x, min_y, max_x, max_y]
}

fn create_ocr_engine(preferred_lang: Option<&str>) -> Result<OcrEngine, String> {
    if let Some(tag) = preferred_lang {
        if !tag.is_empty() && tag != "auto" {
            if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(tag)) {
                if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(eng);
                }
            }
        }
    }

    if let Ok(eng) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(eng);
    }

    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
        for i in 0..langs.Size().unwrap_or(0) {
            if let Ok(lang) = langs.GetAt(i) {
                if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(eng);
                }
            }
        }
    }

    Err("Máy chưa cài gói ngôn ngữ OCR của Windows (Settings → Time & language → Language).".into())
}

/// Sample pixels along the outer rim of a text line box and take the median RGB
/// so Google Lens translation boxes blend naturally into light or dark UI backgrounds.
fn sample_border_bg_color(img: &RgbaImage, rect: [f32; 4]) -> [u8; 4] {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return [255, 255, 255, 240];
    }

    let x0 = (rect[0] - 2.0).max(0.0).min((w - 1) as f32) as u32;
    let y0 = (rect[1] - 2.0).max(0.0).min((h - 1) as f32) as u32;
    let x1 = (rect[2] + 2.0).max(0.0).min((w - 1) as f32) as u32;
    let y1 = (rect[3] + 2.0).max(0.0).min((h - 1) as f32) as u32;

    let mut rs = Vec::with_capacity(24);
    let mut gs = Vec::with_capacity(24);
    let mut bs = Vec::with_capacity(24);

    let steps = 8u32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let sx = (x0 as f32 + (x1.saturating_sub(x0)) as f32 * t) as u32;
        for &sy in &[y0, y1] {
            let p = img.get_pixel(sx.min(w - 1), sy.min(h - 1));
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    }
    let mid_y = (y0 + y1) / 2;
    for &sx in &[x0, x1] {
        let p = img.get_pixel(sx.min(w - 1), mid_y.min(h - 1));
        rs.push(p[0]);
        gs.push(p[1]);
        bs.push(p[2]);
    }

    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid], gs[mid], bs[mid], 242]
}

/// Translate OCR lines in a single HTTPS request via Google Translate public endpoint.
/// ponytail: uses Google's unofficial `client=gtx` endpoint (no API key required);
/// ceiling is rate-limiting under heavy bursts; upgrade path is swapping the URL/parser to an official API key.
pub fn translate_lines(lines: &[String], target_lang: &str) -> Result<TranslateOutput, String> {
    if lines.is_empty() {
        return Ok(TranslateOutput {
            full_translated: String::new(),
            line_translations: Vec::new(),
            detected_lang: None,
            target_lang: target_lang.to_string(),
        });
    }

    let joined = lines.join("\n");
    let (translated, detected_lang) = translate_text_google(&joined, target_lang)?;

    let mut split: Vec<String> = translated.lines().map(|s| s.trim().to_string()).collect();
    if split.len() != lines.len() {
        // Align gracefully if Google merged or broke a line differently
        if split.len() < lines.len() {
            split.resize(lines.len(), String::new());
        } else {
            let tail = split.split_off(lines.len() - 1).join(" ");
            split.push(tail);
        }
    }

    Ok(TranslateOutput {
        full_translated: translated,
        line_translations: split,
        detected_lang,
        target_lang: target_lang.to_string(),
    })
}

fn translate_text_google(text: &str, target_lang: &str) -> Result<(String, Option<String>), String> {
    let path = format!(
        "/translate_a/single?client=gtx&sl=auto&tl={}&dt=t",
        url_encode(target_lang)
    );
    let body = format!("q={}", url_encode(text));
    let response_bytes = winhttp_post_https("translate.googleapis.com", &path, body.as_bytes())?;
    let response_str = String::from_utf8(response_bytes)
        .map_err(|_| "Phản hồi dịch không phải UTF-8 hợp lệ.".to_string())?;
    parse_google_translate_json(&response_str)
}

fn parse_google_translate_json(json_str: &str) -> Result<(String, Option<String>), String> {
    let val: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| format!("Lỗi đọc JSON dịch: {e}"))?;

    let segments = val
        .get(0)
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Định dạng phản hồi dịch không hợp lệ.".to_string())?;

    let mut out = String::new();
    for seg in segments {
        if let Some(chunk) = seg.get(0).and_then(|v| v.as_str()) {
            out.push_str(chunk);
        }
    }

    let detected = val
        .get(2)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Ok((out, detected))
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3 / 2);
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Native Windows HTTPS POST using WinHTTP (zero external TLS crates, respects Windows proxy).
fn winhttp_post_https(host: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let ua = to_wide_null("SnipRust/1.0");
        let session = WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        );
        if session.is_null() {
            return Err("Không mở được phiên mạng WinHTTP.".into());
        }

        // Resolve 5s, connect 6s, send 8s, receive 12s
        let _ = WinHttpSetTimeouts(session, 5000, 6000, 8000, 12000);

        let host_w = to_wide_null(host);
        let connect = WinHttpConnect(session, host_w.as_ptr(), 443, 0);
        if connect.is_null() {
            WinHttpCloseHandle(session);
            return Err("Không kết nối được tới máy chủ dịch.".into());
        }

        let verb_w = to_wide_null("POST");
        let path_w = to_wide_null(path);
        let request = WinHttpOpenRequest(
            connect,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err("Không tạo được yêu cầu HTTPS.".into());
        }

        let headers = to_wide_null("Content-Type: application/x-www-form-urlencoded; charset=utf-8\r\n");
        let _ = WinHttpAddRequestHeaders(
            request,
            headers.as_ptr(),
            u32::MAX,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );

        let sent = WinHttpSendRequest(
            request,
            ptr::null(),
            0,
            body.as_ptr() as *mut _,
            body.len() as u32,
            body.len() as u32,
            0,
        );
        if sent == 0 {
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err("Không gửi được yêu cầu dịch (kiểm tra kết nối mạng).".into());
        }

        if WinHttpReceiveResponse(request, ptr::null_mut()) == 0 {
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return Err("Không nhận được phản hồi từ máy chủ dịch.".into());
        }

        let mut status_code: u32 = 0;
        let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            &mut status_code as *mut _ as *mut _,
            &mut status_size,
            ptr::null_mut(),
        );

        let mut data = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(request, &mut avail) == 0 || avail == 0 {
                break;
            }
            let start = data.len();
            data.resize(start + avail as usize, 0);
            let mut read: u32 = 0;
            if WinHttpReadData(
                request,
                data[start..].as_mut_ptr() as *mut _,
                avail,
                &mut read,
            ) == 0
            {
                break;
            }
            data.truncate(start + read as usize);
        }

        WinHttpCloseHandle(request);
        WinHttpCloseHandle(connect);
        WinHttpCloseHandle(session);

        if status_code >= 400 {
            return Err(format!("Máy chủ dịch trả lỗi HTTP {status_code}."));
        }

        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Annotation;
    use crate::render::{FontBundle, render_annotated};
    use image::Rgba;

    #[test]
    fn url_encodes_utf8_and_newlines() {
        assert_eq!(url_encode("Hello world\n100%"), "Hello%20world%0A100%25");
        assert_eq!(url_encode("Việt"), "Vi%E1%BB%87t");
    }

    #[test]
    fn parses_google_translate_response() {
        let sample = r#"[[["Xin chào\n","Hello\n",null,null,10],["Thế giới","World",null,null,10]],null,"en"]"#;
        let (text, lang) = parse_google_translate_json(sample).expect("parse json");
        assert_eq!(text, "Xin chào\nThế giới");
        assert_eq!(lang.as_deref(), Some("en"));
    }

    #[test]
    fn unrotates_ocr_rect_for_nonzero_text_angle() {
        let r = unrotate_ocr_rect(100.0, 100.0, 50.0, 20.0, 300.0, 200.0, 15.0);
        // Rotating (-200, -100) clockwise by +15 deg moves top-left right (+x) and up (-y)
        assert!(r[0] > 120.0 && r[0] < 140.0, "got min_x={}", r[0]);
        assert!(r[1] > 45.0 && r[1] < 60.0, "got min_y={}", r[1]);
    }

    #[test]
    fn windows_ocr_reads_rendered_english_text() {
        let base = RgbaImage::from_pixel(460, 140, Rgba([255, 255, 255, 255]));
        let fonts = FontBundle::load_windows();
        let anns = vec![Annotation::Text {
            pos: [24.0, 42.0],
            text: "Hello Rust World".into(),
            color: [17, 24, 39, 255],
            font_size: 32.0,
            bg_pill: false,
        }];
        let rendered = render_annotated(&base, &anns, &fonts);
        let out = recognize_image(&rendered, None, None).expect("windows ocr should succeed");
        let lower = out.full_text.to_lowercase();
        assert!(
            lower.contains("hello") && lower.contains("world"),
            "expected OCR to detect rendered text, got: {:?}",
            out.full_text
        );
        assert!(!out.lines.is_empty());
        assert!(!out.lines[0].words.is_empty());

        // Verify sub-region scan offsets coordinates back into full image space
        let sub = recognize_image(&rendered, None, Some([10, 20, 450, 120]))
            .expect("region ocr should succeed");
        assert!(sub.full_text.to_lowercase().contains("hello"));
        assert!(sub.lines[0].rect[0] >= 15.0 && sub.lines[0].rect[1] >= 30.0);
    }
}
