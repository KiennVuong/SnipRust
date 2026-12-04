#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod hotkey;
mod lens;
mod model;
mod render;

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arboard::{Clipboard, ImageData};
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Key, Modifiers, Pos2, Rect, RichText, Sense, Shadow, Shape, Stroke,
    StrokeKind, TextureHandle, TextureOptions, Vec2, ViewportCommand, WindowLevel, pos2, vec2,
};
use image::{GenericImageView, RgbaImage};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};

use crate::capture::ScreenCapture;
use crate::lens::{OcrOutput, TARGET_LANGS, TranslateOutput};
use crate::model::{
    Annotation, Document, PALETTE, ResizeHandle, ShapeKind, Tool, contrast_text_color,
    hit_test_rect_handle, normalize_rect, rect_handles, resize_rect_from_handle,
};
use crate::render::{FontBundle, render_annotated};

fn install_panic_logger() {
    std::panic::set_hook(Box::new(|info| {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let dir = std::path::PathBuf::from(local).join("Programs").join("SnipRust");
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("crash.log"), format!("{info}\n"));
        }
    }));
}

fn main() -> eframe::Result<()> {
    install_panic_logger();

    // If SnipRust is already running in background, wake it up to snip immediately
    if hotkey::signal_existing_instance() {
        return Ok(());
    }
    let trigger_event = hotkey::create_instance_event();

    capture::init_dpi_awareness();
    let start_with_snip = std::env::args().any(|a| a == "--snip");
    let start_in_background = std::env::args().any(|a| a == "--background");

    let icon_rgba = include_bytes!(concat!(env!("OUT_DIR"), "/icon64.rgba")).to_vec();
    let icon = Arc::new(egui::IconData {
        rgba: icon_rgba,
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SnipRust (PrtScr để chụp)")
            .with_icon(icon)
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([680.0, 440.0]),
        ..Default::default()
    };

    eframe::run_native(
        "SnipRust",
        options,
        Box::new(move |cc| {
            let fonts = FontBundle::load_windows();
            install_vietnamese_font(&cc.egui_ctx, &fonts);
            apply_snipping_tool_theme(&cc.egui_ctx);
            let mut app = SnipApp::new(fonts, trigger_event);
            if start_with_snip {
                app.pending_capture = true;
            } else if start_in_background {
                app.start_hidden = true;
            }
            Ok(Box::new(app))
        }),
    )
}

fn install_vietnamese_font(ctx: &egui::Context, fonts: &FontBundle) {
    if let Some(bytes) = &fonts.regular_bytes {
        let mut defs = FontDefinitions::default();
        defs.font_data.insert(
            "viet_ui".to_owned(),
            FontData::from_owned(bytes.clone()).into(),
        );
        if let Some(family) = defs.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "viet_ui".to_owned());
        }
        if let Some(family) = defs.families.get_mut(&FontFamily::Monospace) {
            family.push("viet_ui".to_owned());
        }
        ctx.set_fonts(defs);
    }
}

fn apply_snipping_tool_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.window_fill = Color32::WHITE;
    visuals.panel_fill = Color32::from_rgb(243, 244, 246);
    visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(255, 255, 255);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(212, 216, 224));
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(232, 236, 242);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(238, 242, 248);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(180, 190, 206));
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(219, 234, 254);
    visuals.widgets.active.bg_fill = Color32::from_rgb(219, 234, 254);
    visuals.selection.bg_fill = Color32::from_rgb(0, 103, 192);
    ctx.set_visuals(visuals);
}

fn extract_hwnd(frame: &eframe::Frame) -> Option<isize> {
    let handle = frame.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win) => Some(win.hwnd.get()),
        _ => None,
    }
}

enum Mode {
    Editor,
    Overlay(OverlayState),
}

struct OverlayState {
    capture: ScreenCapture,
    texture: TextureHandle,
    drag_start: Option<Pos2>,
    drag_current: Option<Pos2>,
}

struct ActiveTextInput {
    pos: [f32; 2],
    text: String,
    editing_idx: Option<usize>,
    just_opened: bool,
}

enum DragAction {
    NewRect { start: [f32; 2], current: [f32; 2] },
    NewOval { start: [f32; 2], current: [f32; 2] },
    NewLine { start: [f32; 2], current: [f32; 2] },
    NewArrow { start: [f32; 2], current: [f32; 2] },
    NewPen { points: Vec<[f32; 2]>, color: [u8; 4], stroke: f32 },
    NewBlur { start: [f32; 2], current: [f32; 2] },
    MoveSelected { idx: usize, last_pos: [f32; 2], snapshot_taken: bool },
    ResizeSelected {
        idx: usize,
        handle: ResizeHandle,
        orig_a: [f32; 2],
        orig_b: [f32; 2],
        snapshot_taken: bool,
    },
    Erase { snapshot_taken: bool },
    CropHandle {
        handle: ResizeHandle,
        orig_min: [f32; 2],
        orig_max: [f32; 2],
    },
    CropMove { last_pos: [f32; 2] },
}

struct LensState {
    ocr: Option<OcrOutput>,
    ocr_busy: bool,
    ocr_rx: Option<Receiver<Result<OcrOutput, String>>>,
    ocr_langs: Vec<(String, String)>,
    selected_ocr_lang: String,
    auto_scan_pending: bool,

    /// Per-line, per-word selection state matching `ocr.lines[i].words[j]`
    selected_words: Vec<Vec<bool>>,
    drag_box: Option<([f32; 2], [f32; 2])>,
    region_select_mode: bool,
    scan_region: Option<[u32; 4]>,

    translation: Option<TranslateOutput>,
    translate_busy: bool,
    translate_rx: Option<Receiver<Result<TranslateOutput, String>>>,
    target_lang: String,
    show_translate_overlay: bool,
    show_side_panel: bool,

    side_original_buf: String,
    side_translated_buf: String,
}

impl LensState {
    fn new() -> Self {
        let ocr_langs = lens::available_ocr_languages();
        Self {
            ocr: None,
            ocr_busy: false,
            ocr_rx: None,
            ocr_langs,
            selected_ocr_lang: "auto".to_string(),
            auto_scan_pending: false,
            selected_words: Vec::new(),
            drag_box: None,
            region_select_mode: false,
            scan_region: None,
            translation: None,
            translate_busy: false,
            translate_rx: None,
            target_lang: "vi".to_string(),
            show_translate_overlay: false,
            show_side_panel: false,
            side_original_buf: String::new(),
            side_translated_buf: String::new(),
        }
    }

    fn reset(&mut self) {
        self.ocr = None;
        self.ocr_busy = false;
        self.ocr_rx = None;
        self.auto_scan_pending = false;
        self.selected_words.clear();
        self.drag_box = None;
        self.region_select_mode = false;
        self.scan_region = None;
        self.translation = None;
        self.translate_busy = false;
        self.translate_rx = None;
        self.show_translate_overlay = false;
        self.side_original_buf.clear();
        self.side_translated_buf.clear();
    }

    fn has_selection(&self) -> bool {
        self.selected_words
            .iter()
            .any(|line| line.iter().any(|&selected| selected))
    }

    fn clear_selection(&mut self) {
        for line in &mut self.selected_words {
            line.fill(false);
        }
        self.drag_box = None;
        self.sync_side_original();
    }

    fn selected_text(&self) -> Option<String> {
        let ocr = self.ocr.as_ref()?;
        let mut lines_out = Vec::new();
        for (li, line) in ocr.lines.iter().enumerate() {
            let Some(sel_line) = self.selected_words.get(li) else {
                continue;
            };
            let picked: Vec<&str> = line
                .words
                .iter()
                .enumerate()
                .filter(|(wi, _)| sel_line.get(*wi).copied().unwrap_or(false))
                .map(|(_, w)| w.text.as_str())
                .collect();
            if !picked.is_empty() {
                lines_out.push(picked.join(" "));
            }
        }
        if lines_out.is_empty() {
            None
        } else {
            Some(lines_out.join("\n"))
        }
    }

    fn sync_side_original(&mut self) {
        if let Some(sel) = self.selected_text() {
            self.side_original_buf = sel;
        } else if let Some(ocr) = &self.ocr {
            self.side_original_buf = ocr.full_text.clone();
        }
    }
}

struct SnipApp {
    mode: Mode,
    pending_capture: bool,
    start_hidden: bool,
    hwnd: Option<isize>,
    trigger_event: Option<isize>,
    hotkey_tx: Option<Sender<Result<ScreenCapture, String>>>,
    hotkey_rx: Option<Receiver<Result<ScreenCapture, String>>>,
    capture_delay_secs: u64,
    fonts: FontBundle,
    base_image: Option<RgbaImage>,
    base_texture: Option<TextureHandle>,
    doc: Document,

    tool: Tool,
    last_shape: ShapeKind,
    prev_tool_before_crop: Tool,
    crop_rect: Option<([f32; 2], [f32; 2])>,
    show_subbar: bool,

    color: [u8; 4],
    highlighter_color: [u8; 4],
    stroke_size: f32,
    blur_block_size: u32,
    font_size: f32,
    number_radius: f32,
    shape_filled: bool,
    text_bg_pill: bool,

    selected_idx: Option<usize>,
    drag: Option<DragAction>,
    active_text: Option<ActiveTextInput>,

    zoom: f32,
    prev_ctrl_v: bool,
    saved_editor_size: Vec2,
    saved_editor_pos: Option<Pos2>,
    status_msg: Option<(String, Instant, bool)>,
    lens: LensState,
}

impl SnipApp {
    fn new(fonts: FontBundle, trigger_event: Option<isize>) -> Self {
        Self {
            mode: Mode::Editor,
            pending_capture: false,
            start_hidden: false,
            hwnd: None,
            trigger_event,
            hotkey_tx: None,
            hotkey_rx: None,
            capture_delay_secs: 0,
            fonts,
            base_image: None,
            base_texture: None,
            doc: Document::default(),
            tool: Tool::Shape(ShapeKind::Rect),
            last_shape: ShapeKind::Rect,
            prev_tool_before_crop: Tool::Shape(ShapeKind::Rect),
            crop_rect: None,
            show_subbar: true,
            color: PALETTE[0].1,             // Green #22C55E (matches SketchUp screenshot)
            highlighter_color: PALETTE[2].1, // Yellow
            stroke_size: 4.0,
            blur_block_size: 12,
            font_size: 20.0,
            number_radius: 17.0,
            shape_filled: false,
            text_bg_pill: true,
            selected_idx: None,
            drag: None,
            active_text: None,
            zoom: 1.0,
            prev_ctrl_v: false,
            saved_editor_size: vec2(1100.0, 720.0),
            saved_editor_pos: None,
            status_msg: None,
            lens: LensState::new(),
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_msg = Some((msg.into(), Instant::now(), is_error));
    }

    fn load_image(&mut self, ctx: &egui::Context, img: RgbaImage) {
        let size = [img.width() as usize, img.height() as usize];
        let color_img = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        let tex = ctx.load_texture("snip_base", color_img, TextureOptions::LINEAR);
        self.base_image = Some(img);
        self.base_texture = Some(tex);
        self.doc = Document::default();
        self.selected_idx = None;
        self.drag = None;
        self.active_text = None;
        self.zoom = 1.0;
        self.crop_rect = None;
        if self.tool == Tool::Crop {
            self.tool = self.prev_tool_before_crop;
        }
        self.lens.reset();
        if self.tool == Tool::Lens {
            self.lens.auto_scan_pending = true;
        }
    }

    fn save_editor_window_geometry(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            if let Some(outer) = i.viewport().outer_rect {
                self.saved_editor_pos = Some(outer.min);
            }
            if let Some(inner) = i.viewport().inner_rect {
                if inner.width() >= 400.0 && inner.height() >= 300.0 {
                    self.saved_editor_size = inner.size();
                }
            }
        });
    }

    fn do_capture_now(&mut self, ctx: &egui::Context, hwnd: Option<isize>) {
        self.commit_active_text();
        self.save_editor_window_geometry(ctx);

        if self.capture_delay_secs > 0 {
            if let Some(tx) = self.hotkey_tx.clone() {
                hotkey::spawn_delayed_capture(hwnd, self.capture_delay_secs, tx, ctx.clone());
                return;
            }
        }

        match capture::capture_after_hiding(hwnd) {
            Ok(cap) => self.enter_overlay(ctx, cap),
            Err(err) => self.set_status(err, true),
        }
    }

    fn enter_overlay(&mut self, ctx: &egui::Context, cap: ScreenCapture) {
        let ppp = ctx.pixels_per_point().max(1.0);
        let size = [cap.width as usize, cap.height as usize];
        let color_img = ColorImage::from_rgba_unmultiplied(size, cap.image.as_raw());
        let texture = ctx.load_texture("capture_overlay", color_img, TextureOptions::LINEAR);

        ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
        ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos2(
            cap.x as f32 / ppp,
            cap.y as f32 / ppp,
        )));
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(
            cap.width as f32 / ppp,
            cap.height as f32 / ppp,
        )));
        ctx.send_viewport_cmd(ViewportCommand::Focus);

        self.mode = Mode::Overlay(OverlayState {
            capture: cap,
            texture,
            drag_start: None,
            drag_current: None,
        });
    }

    fn exit_overlay_to_editor(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
        ctx.send_viewport_cmd(ViewportCommand::Decorations(true));
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(self.saved_editor_size));
        if let Some(pos) = self.saved_editor_pos {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        }
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.mode = Mode::Editor;
    }

    fn paste_from_clipboard(&mut self, ctx: &egui::Context) {
        match Clipboard::new().and_then(|mut cb| cb.get_image()) {
            Ok(img) => {
                if let Some(rgba) =
                    RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())
                {
                    let (w, h) = (rgba.width(), rgba.height());
                    self.load_image(ctx, rgba);
                    self.set_status(format!("Đã dán ảnh từ Clipboard ({w}x{h} px)"), false);
                } else {
                    self.set_status("Dữ liệu ảnh trong Clipboard không hợp lệ.", true);
                }
            }
            Err(_) => {
                self.set_status("Clipboard hiện chưa có ảnh. Hãy chụp mới (+ New) hoặc copy ảnh trước.", true);
            }
        }
    }

    fn clear_workspace(&mut self) {
        self.base_image = None;
        self.base_texture = None;
        self.doc = Document::default();
        self.selected_idx = None;
        self.drag = None;
        self.active_text = None;
        self.zoom = 1.0;
        self.crop_rect = None;
        if self.tool == Tool::Crop {
            self.tool = self.prev_tool_before_crop;
        }
        self.lens.reset();
    }

    fn copy_text_to_clipboard(&mut self, text: &str, label: &str) {
        if text.trim().is_empty() {
            self.set_status("Chưa có chữ để copy.", true);
            return;
        }
        match Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
            Ok(()) => self.set_status(format!("Đã copy {label} vào Clipboard!"), false),
            Err(e) => self.set_status(format!("Lỗi copy chữ: {e}"), true),
        }
    }

    fn start_ocr(&mut self, ctx: &egui::Context) {
        let Some(base) = self.base_image.clone() else {
            self.set_status("Chưa có ảnh để quét chữ.", true);
            return;
        };
        let lang = if self.lens.selected_ocr_lang == "auto" {
            None
        } else {
            Some(self.lens.selected_ocr_lang.clone())
        };
        let region = self.lens.scan_region;
        let (tx, rx) = mpsc::channel();
        self.lens.ocr_rx = Some(rx);
        self.lens.ocr_busy = true;
        self.lens.auto_scan_pending = false;
        self.lens.translation = None;
        self.lens.show_translate_overlay = false;
        self.lens.side_translated_buf.clear();
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            let res = lens::recognize_image(&base, lang.as_deref(), region);
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn start_translate(&mut self, ctx: &egui::Context, use_side_buffer: bool) {
        let lines_to_translate: Vec<String> = if use_side_buffer {
            self.lens
                .side_original_buf
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        } else if let Some(ocr) = &self.lens.ocr {
            ocr.lines.iter().map(|l| l.text.clone()).collect()
        } else {
            Vec::new()
        };

        if lines_to_translate.is_empty() {
            self.set_status("Không có chữ nào để dịch.", true);
            return;
        }

        let target = self.lens.target_lang.clone();
        let (tx, rx) = mpsc::channel();
        self.lens.translate_rx = Some(rx);
        self.lens.translate_busy = true;
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            let res = lens::translate_lines(&lines_to_translate, &target);
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn poll_lens_jobs(&mut self, ctx: &egui::Context) {
        if self.lens.auto_scan_pending && self.base_image.is_some() && !self.lens.ocr_busy {
            self.start_ocr(ctx);
        }

        let mut ocr_done = None;
        if let Some(rx) = &self.lens.ocr_rx {
            if let Ok(res) = rx.try_recv() {
                ocr_done = Some(res);
            }
        }
        if let Some(res) = ocr_done {
            self.lens.ocr_rx = None;
            self.lens.ocr_busy = false;
            match res {
                Ok(out) => {
                    let line_count = out.lines.len();
                    self.lens.selected_words = out
                        .lines
                        .iter()
                        .map(|l| vec![false; l.words.len()])
                        .collect();
                    self.lens.side_original_buf = out.full_text.clone();
                    self.lens.ocr = Some(out);
                    if line_count == 0 {
                        self.set_status("Không tìm thấy chữ nào trong ảnh này.", true);
                    } else {
                        self.lens.show_side_panel = true;
                        self.set_status(
                            format!("Đã quét {line_count} dòng chữ — kéo chọn để copy hoặc bấm Dịch"),
                            false,
                        );
                    }
                }
                Err(e) => self.set_status(e, true),
            }
        }

        let mut tr_done = None;
        if let Some(rx) = &self.lens.translate_rx {
            if let Ok(res) = rx.try_recv() {
                tr_done = Some(res);
            }
        }
        if let Some(res) = tr_done {
            self.lens.translate_rx = None;
            self.lens.translate_busy = false;
            match res {
                Ok(out) => {
                    let detected = out
                        .detected_lang
                        .as_deref()
                        .unwrap_or("auto")
                        .to_uppercase();
                    let target = out.target_lang.to_uppercase();
                    self.lens.side_translated_buf = out.full_translated.clone();
                    let matches_ocr_lines = self
                        .lens
                        .ocr
                        .as_ref()
                        .map(|o| o.lines.len() == out.line_translations.len())
                        .unwrap_or(false);
                    self.lens.translation = Some(out);
                    self.lens.show_side_panel = true;
                    if matches_ocr_lines {
                        self.lens.show_translate_overlay = true;
                    }
                    self.set_status(format!("Đã dịch ({detected} → {target})!"), false);
                }
                Err(e) => self.set_status(e, true),
            }
        }
    }

    fn discard_and_hide(&mut self) {
        self.clear_workspace();
        hotkey::hide_to_background(self.hwnd);
    }

    fn copy_to_clipboard_and_hide(&mut self) {
        self.commit_active_text();
        let Some(base) = &self.base_image else {
            self.set_status("Chưa có ảnh để copy.", true);
            return;
        };
        let rendered = render_annotated(base, &self.doc.annotations, &self.fonts);
        match write_image_to_clipboard(&rendered) {
            Ok(()) => {
                self.clear_workspace();
                self.set_status("Đã copy bản chỉnh sửa vào Clipboard!", false);
                hotkey::hide_to_background(self.hwnd);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn apply_crop(&mut self, ctx: &egui::Context) {
        let Some((cmin, cmax)) = self.crop_rect.take() else {
            return;
        };
        let Some(base) = self.base_image.clone() else {
            return;
        };
        let (bw, bh) = base.dimensions();
        let cx = (cmin[0].round().max(0.0) as u32).min(bw.saturating_sub(1));
        let cy = (cmin[1].round().max(0.0) as u32).min(bh.saturating_sub(1));
        let cx1 = (cmax[0].round().max((cx + 1) as f32) as u32).min(bw);
        let cy1 = (cmax[1].round().max((cy + 1) as f32) as u32).min(bh);
        let cw = cx1.saturating_sub(cx).max(1);
        let ch = cy1.saturating_sub(cy).max(1);

        let cropped = base.view(cx, cy, cw, ch).to_image();
        let size = [cropped.width() as usize, cropped.height() as usize];
        let color_img = ColorImage::from_rgba_unmultiplied(size, cropped.as_raw());
        let tex = ctx.load_texture("snip_base", color_img, TextureOptions::LINEAR);

        // Keep existing annotations shifted to the new cropped origin
        if !self.doc.annotations.is_empty() && (cx > 0 || cy > 0) {
            self.doc.snapshot();
            for ann in &mut self.doc.annotations {
                ann.translate(-(cx as f32), -(cy as f32));
            }
        }
        self.base_image = Some(cropped);
        self.base_texture = Some(tex);
        self.selected_idx = None;
        self.drag = None;
        self.zoom = 1.0;
        self.lens.reset();
        self.tool = self.prev_tool_before_crop;

        if let Some(img) = &self.base_image {
            let rendered = render_annotated(img, &self.doc.annotations, &self.fonts);
            let _ = write_image_to_clipboard(&rendered);
        }
        self.set_status(format!("Đã cắt ảnh còn {cw}x{ch} px và cập nhật Clipboard!"), false);
    }

    fn cancel_crop(&mut self) {
        self.crop_rect = None;
        self.drag = None;
        if self.tool == Tool::Crop {
            self.tool = self.prev_tool_before_crop;
        }
    }

    fn erase_at(&mut self, p: [f32; 2], tol: f32, snapshot_taken: &mut bool) {
        if let Some(idx) = self.doc.hit_test_top(p, tol) {
            if !*snapshot_taken {
                self.doc.snapshot();
                *snapshot_taken = true;
            }
            self.doc.annotations.remove(idx);
            if self.selected_idx == Some(idx) {
                self.selected_idx = None;
            } else if let Some(sel) = self.selected_idx {
                if sel > idx {
                    self.selected_idx = Some(sel - 1);
                }
            }
        }
    }

    fn update_selected_shape_style(&mut self, update_color: bool, update_stroke: bool, update_filled: bool) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(ann) = self.doc.annotations.get(idx) else {
            return;
        };
        let mut updated = ann.clone();
        let mut changed = false;
        if update_color {
            changed |= updated.set_color(self.color);
        }
        if update_stroke {
            changed |= updated.set_stroke(self.stroke_size);
        }
        if update_filled {
            changed |= updated.set_filled(self.shape_filled);
        }
        if changed {
            self.doc.snapshot();
            self.doc.annotations[idx] = updated;
        }
    }

    fn save_png(&mut self) {
        self.commit_active_text();
        let Some(base) = &self.base_image else {
            self.set_status("Chưa có ảnh để lưu.", true);
            return;
        };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let default_name = format!("snip_{ts}.png");
        let Some(path) = rfd::FileDialog::new()
            .add_filter("PNG Image", &["png"])
            .set_file_name(&default_name)
            .save_file()
        else {
            return;
        };

        let rendered = render_annotated(base, &self.doc.annotations, &self.fonts);
        match rendered.save(&path) {
            Ok(()) => self.set_status(format!("Đã lưu: {}", path.display()), false),
            Err(e) => self.set_status(format!("Lỗi lưu file: {e}"), true),
        }
    }

    fn commit_active_text(&mut self) {
        let Some(active) = self.active_text.take() else {
            return;
        };
        let trimmed = active.text.trim_end().to_string();
        if let Some(idx) = active.editing_idx {
            if idx < self.doc.annotations.len() {
                if trimmed.is_empty() {
                    self.doc.remove(idx);
                    self.selected_idx = None;
                } else {
                    self.doc.snapshot();
                    if let Annotation::Text { text, .. } = &mut self.doc.annotations[idx] {
                        *text = trimmed;
                    }
                    self.selected_idx = Some(idx);
                }
            }
        } else if !trimmed.is_empty() {
            self.doc.push(Annotation::Text {
                pos: active.pos,
                text: trimmed,
                color: self.color,
                font_size: self.font_size,
                bg_pill: self.text_bg_pill,
            });
            self.selected_idx = Some(self.doc.annotations.len() - 1);
        }
    }

    fn select_tool(&mut self, tool: Tool) {
        self.commit_active_text();
        if tool == Tool::Crop {
            if self.base_image.is_none() {
                return;
            }
            if self.tool != Tool::Crop {
                self.prev_tool_before_crop = self.tool;
            }
            if let Some(img) = &self.base_image {
                self.crop_rect = Some(([0.0, 0.0], [img.width() as f32, img.height() as f32]));
            }
            self.selected_idx = None;
        } else {
            self.crop_rect = None;
        }
        if let Tool::Shape(sk) = tool {
            self.last_shape = sk;
        }
        self.tool = tool;
        self.show_subbar = true;
        if tool == Tool::Lens && self.base_image.is_some() && self.lens.ocr.is_none() && !self.lens.ocr_busy {
            self.lens.auto_scan_pending = true;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let typing = self.active_text.is_some() || ctx.wants_keyboard_input();

        // egui-winit intercepts Ctrl+V and drops the key event when clipboard has an image (non-text).
        // Edge-detect physical Ctrl+V while focused so image paste works seamlessly.
        let focused = ctx.input(|i| i.focused);
        let ctrl_v_now = if focused && !typing {
            unsafe { (GetAsyncKeyState(VK_CONTROL as i32) < 0) && (GetAsyncKeyState(b'V' as i32) < 0) }
        } else {
            false
        };
        let hw_ctrl_v = ctrl_v_now && !self.prev_ctrl_v;
        self.prev_ctrl_v = ctrl_v_now;

        let keys = ctx.input(|i| {
            let cmd = i.modifiers.matches_logically(Modifiers::COMMAND);
            let cmd_shift = i.modifiers.matches_logically(Modifiers::COMMAND | Modifiers::SHIFT);
            let plain = !typing && !i.modifiers.command && !i.modifiers.alt;
            // egui-winit translates Ctrl+C / Ctrl+V into Event::Copy / Event::Paste instead of Key::C / Key::V
            let ev_copy = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
            let ev_paste = i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
            (
                cmd && i.key_pressed(Key::N),
                !typing && (ev_copy || (cmd && i.key_pressed(Key::C))),
                !typing && (hw_ctrl_v || ev_paste || (cmd && i.key_pressed(Key::V))),
                cmd && i.key_pressed(Key::S),
                !typing && cmd && i.key_pressed(Key::Z),
                !typing && ((cmd && i.key_pressed(Key::Y)) || (cmd_shift && i.key_pressed(Key::Z))),
                plain && (i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace)),
                i.key_pressed(Key::Escape),
                plain && i.key_pressed(Key::V),
                plain && i.key_pressed(Key::P),
                plain && i.key_pressed(Key::H),
                plain && i.key_pressed(Key::R),
                plain && i.key_pressed(Key::O),
                plain && i.key_pressed(Key::L),
                plain && i.key_pressed(Key::A),
                plain && i.key_pressed(Key::T),
                plain && i.key_pressed(Key::N),
                plain && i.key_pressed(Key::Q),
                plain && i.key_pressed(Key::E),
                plain && i.key_pressed(Key::B),
                plain && i.key_pressed(Key::C),
                plain && i.key_pressed(Key::Enter),
            )
        });

        let (cmd_n, cmd_c, cmd_v, cmd_s, cmd_z, cmd_y, del, esc, kv, kp, kh, kr, ko, kl, ka, kt, kn, kq, ke, kb, kc, kenter) = keys;

        if cmd_n {
            self.pending_capture = true;
            return;
        }
        if cmd_s {
            self.save_png();
        }
        if cmd_c {
            if self.tool == Tool::Lens && self.lens.ocr.is_some() {
                if let Some(sel) = self.lens.selected_text() {
                    self.copy_text_to_clipboard(&sel, "chữ đang chọn");
                } else if self.lens.show_translate_overlay && !self.lens.side_translated_buf.is_empty() {
                    let tr = self.lens.side_translated_buf.clone();
                    self.copy_text_to_clipboard(&tr, "bản dịch");
                } else if let Some(ocr) = &self.lens.ocr {
                    let full = ocr.full_text.clone();
                    self.copy_text_to_clipboard(&full, "toàn bộ chữ");
                }
                return;
            }
            self.copy_to_clipboard_and_hide();
            return;
        }
        if cmd_v {
            self.paste_from_clipboard(ctx);
        }
        if cmd_y {
            if self.doc.redo() {
                self.selected_idx = None;
            }
        } else if cmd_z {
            if self.doc.undo() {
                self.selected_idx = None;
            }
        }
        if del {
            if let Some(idx) = self.selected_idx.take() {
                self.doc.remove(idx);
            }
        }
        if esc {
            if self.active_text.is_some() {
                self.active_text = None;
            } else if self.tool == Tool::Crop {
                self.cancel_crop();
            } else if self.tool == Tool::Lens && self.lens.has_selection() {
                self.lens.clear_selection();
            } else {
                self.discard_and_hide();
                return;
            }
        }
        if kenter && self.tool == Tool::Crop {
            self.apply_crop(ctx);
            return;
        }

        if kv {
            self.select_tool(Tool::Select);
        } else if kp {
            self.select_tool(Tool::Pen);
        } else if kh {
            self.select_tool(Tool::Highlighter);
        } else if ke {
            self.select_tool(Tool::Eraser);
        } else if kb {
            self.select_tool(Tool::Blur);
        } else if kr {
            self.select_tool(Tool::Shape(ShapeKind::Rect));
        } else if ko {
            self.select_tool(Tool::Shape(ShapeKind::Oval));
        } else if kl {
            self.select_tool(Tool::Shape(ShapeKind::Line));
        } else if ka {
            self.select_tool(Tool::Shape(ShapeKind::Arrow));
        } else if kt {
            self.select_tool(Tool::Text);
        } else if kn {
            self.select_tool(Tool::Number);
        } else if kc {
            self.select_tool(Tool::Crop);
        } else if kq {
            self.select_tool(Tool::Lens);
        }
    }

    /// Main Windows 11 Snipping Tool top bar
    fn ui_toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("win11_toolbar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(245, 246, 248))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(224, 227, 232)))
                    .inner_margin(egui::Margin::symmetric(12, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 0.0);

                    // Left: [+ New] + [Delay] + [Paste]
                    let new_btn = egui::Button::new(
                        RichText::new("+ New")
                            .size(13.5)
                            .strong()
                            .color(Color32::from_rgb(17, 24, 39)),
                    )
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(203, 213, 225)))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(72.0, 32.0));
                    if ui.add(new_btn).on_hover_text("Chụp vùng màn hình mới (PrtScr hoặc Ctrl+N)").clicked() {
                        self.pending_capture = true;
                    }

                    let delay_label = match self.capture_delay_secs {
                        0 => "0s",
                        3 => "3s",
                        _ => "5s",
                    };
                    egui::ComboBox::from_id_salt("capture_delay_combo")
                        .selected_text(format!("⏱ {delay_label}"))
                        .width(54.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.capture_delay_secs, 0, "Không trễ (0s)");
                            ui.selectable_value(&mut self.capture_delay_secs, 3, "Trễ 3 giây");
                            ui.selectable_value(&mut self.capture_delay_secs, 5, "Trễ 5 giây");
                        })
                        .response
                        .on_hover_text("Hẹn giờ chụp để kịp mở menu chuột phải hoặc tooltip");

                    if icon_button(ui, false, "Dán ảnh từ Clipboard (Ctrl+V)", |p, r, fg| {
                        draw_icon_paste(p, r, fg);
                    })
                    .clicked()
                    {
                        self.paste_from_clipboard(ctx);
                    }

                    ui.add_space(6.0);
                    toolbar_divider(ui);
                    ui.add_space(6.0);

                    // Center: Classic Snipping Tool icons + Text (T) + Number (1)
                    if icon_button(ui, self.tool == Tool::Select, "Chọn / Di chuyển / Xóa (V)", |p, r, fg| {
                        draw_icon_cursor(p, r, fg);
                    })
                    .clicked()
                    {
                        self.select_tool(Tool::Select);
                    }

                    let pen_color = c32(self.color);
                    if icon_button(ui, self.tool == Tool::Pen, "Bút vẽ (P)", |p, r, fg| {
                        draw_icon_pen(p, r, fg, pen_color);
                    })
                    .clicked()
                    {
                        self.select_tool(Tool::Pen);
                    }

                    let hl_color = c32(self.highlighter_color);
                    if icon_button(ui, self.tool == Tool::Highlighter, "Bút dạ quang (H)", |p, r, fg| {
                        draw_icon_highlighter(p, r, fg, hl_color);
                    })
                    .clicked()
                    {
                        self.select_tool(Tool::Highlighter);
                    }

                    if icon_button(ui, self.tool == Tool::Eraser, "Cục tẩy xóa nét / hình (E)", |p, r, fg| {
                        draw_icon_eraser(p, r, fg);
                    })
                    .clicked()
                    {
                        self.select_tool(Tool::Eraser);
                    }

                    if icon_button(ui, self.tool == Tool::Blur, "Làm mờ / Che thông tin nhạy cảm (B)", |p, r, fg| {
                        draw_icon_blur(p, r, fg);
                    })
                    .clicked()
                    {
                        if self.tool == Tool::Blur {
                            self.show_subbar = !self.show_subbar;
                        } else {
                            self.select_tool(Tool::Blur);
                        }
                    }

                    let is_shape = matches!(self.tool, Tool::Shape(_));
                    if icon_button(
                        ui,
                        is_shape,
                        "Hình khối: Khung (R), Tròn (O), Đường (L), Mũi tên (A)",
                        |p, r, fg| {
                            draw_icon_shapes(p, r, fg);
                        },
                    )
                    .clicked()
                    {
                        if is_shape {
                            self.show_subbar = !self.show_subbar;
                        } else {
                            self.select_tool(Tool::Shape(self.last_shape));
                        }
                    }

                    // Text tool [T]
                    if icon_button(ui, self.tool == Tool::Text, "Ghi chữ tiếng Việt (T)", |p, r, fg| {
                        draw_icon_text(p, r, fg);
                    })
                    .clicked()
                    {
                        if self.tool == Tool::Text {
                            self.show_subbar = !self.show_subbar;
                        } else {
                            self.select_tool(Tool::Text);
                        }
                    }

                    // Step Number tool [(1)]
                    let badge_col = c32(self.color);
                    let next_num = self.doc.next_number;
                    if icon_button(
                        ui,
                        self.tool == Tool::Number,
                        "Đánh số thứ tự 1, 2, 3... (N)",
                        |p, r, _| {
                            draw_icon_number(p, r, badge_col, next_num);
                        },
                    )
                    .clicked()
                    {
                        if self.tool == Tool::Number {
                            self.show_subbar = !self.show_subbar;
                        } else {
                            self.select_tool(Tool::Number);
                        }
                    }

                    // Image Crop tool (C)
                    let has_img_crop = self.base_image.is_some();
                    if icon_button_enabled(
                        ui,
                        has_img_crop,
                        "Cắt ảnh sau khi chụp (C)",
                        |p, r, fg| {
                            let col = if self.tool == Tool::Crop {
                                Color32::from_rgb(0, 88, 168)
                            } else {
                                fg
                            };
                            draw_icon_crop(p, r, col);
                        },
                    )
                    .clicked()
                    {
                        if self.tool == Tool::Crop {
                            self.cancel_crop();
                        } else {
                            self.select_tool(Tool::Crop);
                        }
                    }

                    // Google Lens style English OCR + Translate tool (Q)
                    if icon_button(
                        ui,
                        self.tool == Tool::Lens,
                        "Quét chữ tiếng Anh & Dịch (Q)",
                        |p, r, fg| {
                            draw_icon_lens(p, r, fg);
                        },
                    )
                    .clicked()
                    {
                        if self.tool == Tool::Lens {
                            if self.lens.ocr.is_none() && !self.lens.ocr_busy {
                                self.start_ocr(ctx);
                            } else {
                                self.show_subbar = !self.show_subbar;
                            }
                        } else {
                            self.select_tool(Tool::Lens);
                        }
                    }

                    ui.add_space(6.0);
                    toolbar_divider(ui);
                    ui.add_space(6.0);

                    // Undo / Redo
                    if icon_button_enabled(ui, self.doc.can_undo(), "Hoàn tác (Ctrl+Z)", |p, r, fg| {
                        draw_icon_undo(p, r, fg);
                    })
                    .clicked()
                    {
                        self.commit_active_text();
                        self.doc.undo();
                        self.selected_idx = None;
                    }

                    if icon_button_enabled(ui, self.doc.can_redo(), "Làm lại (Ctrl+Y)", |p, r, fg| {
                        draw_icon_redo(p, r, fg);
                    })
                    .clicked()
                    {
                        self.commit_active_text();
                        self.doc.redo();
                        self.selected_idx = None;
                    }

                    // Right side: Save + Copy
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let has_img = self.base_image.is_some();

                        let copy_btn = egui::Button::new(
                            RichText::new("Copy")
                                .size(13.0)
                                .strong()
                                .color(if has_img { Color32::WHITE } else { Color32::from_rgb(156, 163, 175) }),
                        )
                        .fill(if has_img {
                            Color32::from_rgb(0, 103, 192)
                        } else {
                            Color32::from_rgb(229, 231, 235)
                        })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(64.0, 32.0));
                        if ui
                            .add_enabled(has_img, copy_btn)
                            .on_hover_text("Copy ảnh vào Clipboard và ẩn (Ctrl+C)")
                            .clicked()
                        {
                            self.copy_to_clipboard_and_hide();
                        }

                        if icon_button_enabled(ui, has_img, "Lưu file PNG (Ctrl+S)", |p, r, fg| {
                            draw_icon_save(p, r, fg);
                        })
                        .clicked()
                        {
                            self.save_png();
                        }
                    });
                });
            });
    }

    /// Floating white sub-toolbar right under the main toolbar (exact Windows 11 Snipping Tool style)
    fn ui_floating_subbar(&mut self, ctx: &egui::Context, canvas_rect: Rect) {
        if !self.show_subbar || self.base_image.is_none() {
            return;
        }

        let bar_y = canvas_rect.min.y + 10.0;
        let center_x = canvas_rect.center().x;

        egui::Area::new(egui::Id::new("floating_tool_subbar"))
            .anchor(Align2::CENTER_TOP, vec2(center_x - ctx.screen_rect().center().x, bar_y))
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(212, 217, 226)))
                    .corner_radius(CornerRadius::same(10))
                    .shadow(Shadow {
                        offset: [0, 3],
                        blur: 10,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(0, 0, 0, 28),
                    })
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 0.0);

                            match self.tool {
                                Tool::Shape(active_shape) => {
                                    if icon_button(ui, active_shape == ShapeKind::Rect, "Hình chữ nhật (R)", |p, r, fg| {
                                        draw_icon_rect(p, r, fg);
                                    })
                                    .clicked()
                                    {
                                        self.select_tool(Tool::Shape(ShapeKind::Rect));
                                    }
                                    if icon_button(ui, active_shape == ShapeKind::Oval, "Hình tròn / Oval (O)", |p, r, fg| {
                                        draw_icon_oval(p, r, fg);
                                    })
                                    .clicked()
                                    {
                                        self.select_tool(Tool::Shape(ShapeKind::Oval));
                                    }
                                    if icon_button(ui, active_shape == ShapeKind::Line, "Đường thẳng (L)", |p, r, fg| {
                                        draw_icon_line(p, r, fg);
                                    })
                                    .clicked()
                                    {
                                        self.select_tool(Tool::Shape(ShapeKind::Line));
                                    }
                                    if icon_button(ui, active_shape == ShapeKind::Arrow, "Mũi tên (A)", |p, r, fg| {
                                        draw_icon_arrow(p, r, fg);
                                    })
                                    .clicked()
                                    {
                                        self.select_tool(Tool::Shape(ShapeKind::Arrow));
                                    }

                                    let prev_filled = self.shape_filled;
                                    if matches!(active_shape, ShapeKind::Rect | ShapeKind::Oval) {
                                        toolbar_divider(ui);
                                        ui.checkbox(&mut self.shape_filled, "Fill");
                                    }

                                    toolbar_divider(ui);
                                    let prev_color = self.color;
                                    ui_color_swatches(ui, &mut self.color);
                                    toolbar_divider(ui);
                                    let prev_stroke = self.stroke_size;
                                    ui.label(RichText::new("Nét").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.stroke_size, 2.0..=12.0)
                                            .show_value(false)
                                            .step_by(1.0),
                                    );
                                    ui.label(RichText::new(format!("{:.0}", self.stroke_size)).small());

                                    let c_chg = self.color != prev_color;
                                    let s_chg = (self.stroke_size - prev_stroke).abs() > 0.01;
                                    let f_chg = self.shape_filled != prev_filled;
                                    if c_chg || s_chg || f_chg {
                                        self.update_selected_shape_style(c_chg, s_chg, f_chg);
                                    }
                                }
                                Tool::Eraser => {
                                    ui.label(
                                        RichText::new("Click hoặc kéo qua nét vẽ / hình để tẩy")
                                            .small()
                                            .color(Color32::from_rgb(75, 85, 99)),
                                    );
                                    if !self.doc.annotations.is_empty() {
                                        toolbar_divider(ui);
                                        if ui.small_button("Xóa hết tất cả").clicked() {
                                            self.doc.clear();
                                            self.selected_idx = None;
                                        }
                                    }
                                }
                                Tool::Blur => {
                                    let prev_bs = self.blur_block_size;
                                    ui.label(RichText::new("Mức mờ").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.blur_block_size, 6..=28)
                                            .show_value(false),
                                    );
                                    ui.label(RichText::new(format!("{}px", self.blur_block_size)).small());
                                    if self.blur_block_size != prev_bs {
                                        if let Some(idx) = self.selected_idx {
                                            if let Some(ann) = self.doc.annotations.get(idx) {
                                                let mut updated = ann.clone();
                                                if updated.set_blur_block_size(self.blur_block_size) {
                                                    self.doc.snapshot();
                                                    self.doc.annotations[idx] = updated;
                                                }
                                            }
                                        }
                                    }
                                    toolbar_divider(ui);
                                    ui.label(
                                        RichText::new("Kéo khung để che SĐT, mật khẩu, địa chỉ...")
                                            .small()
                                            .color(Color32::from_rgb(75, 85, 99)),
                                    );
                                }
                                Tool::Crop => {
                                    let mut do_apply = false;
                                    let mut do_reset = false;
                                    let mut do_cancel = false;
                                    if let Some((cmin, cmax)) = self.crop_rect {
                                        let cw = (cmax[0] - cmin[0]).round().max(1.0) as u32;
                                        let ch = (cmax[1] - cmin[1]).round().max(1.0) as u32;
                                        ui.label(
                                            RichText::new(format!("Khung cắt: {cw} × {ch} px"))
                                                .small()
                                                .strong()
                                                .color(Color32::from_rgb(31, 41, 55)),
                                        );
                                        toolbar_divider(ui);
                                    }
                                    let apply_btn = egui::Button::new(
                                        RichText::new("Áp dụng (Enter)")
                                            .small()
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(Color32::from_rgb(0, 103, 192))
                                    .corner_radius(CornerRadius::same(5))
                                    .min_size(vec2(96.0, 22.0));
                                    if ui.add(apply_btn).clicked() {
                                        do_apply = true;
                                    }
                                    if ui.small_button("Đặt lại").clicked() {
                                        do_reset = true;
                                    }
                                    if ui.small_button("Hủy (Esc)").clicked() {
                                        do_cancel = true;
                                    }
                                    if do_apply {
                                        self.apply_crop(ctx);
                                    } else if do_reset {
                                        if let Some(img) = &self.base_image {
                                            self.crop_rect = Some(([0.0, 0.0], [img.width() as f32, img.height() as f32]));
                                        }
                                    } else if do_cancel {
                                        self.cancel_crop();
                                    }
                                }
                                Tool::Pen => {
                                    ui_color_swatches(ui, &mut self.color);
                                    toolbar_divider(ui);
                                    ui.label(RichText::new("Cỡ bút").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.stroke_size, 2.0..=14.0)
                                            .show_value(false)
                                            .step_by(1.0),
                                    );
                                    ui.label(RichText::new(format!("{:.0}", self.stroke_size)).small());
                                }
                                Tool::Highlighter => {
                                    ui_color_swatches(ui, &mut self.highlighter_color);
                                    toolbar_divider(ui);
                                    ui.label(RichText::new("Độ rộng").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.stroke_size, 3.0..=12.0)
                                            .show_value(false)
                                            .step_by(1.0),
                                    );
                                }
                                Tool::Text => {
                                    ui_color_swatches(ui, &mut self.color);
                                    toolbar_divider(ui);
                                    ui.label(RichText::new("Cỡ chữ").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.font_size, 12.0..=48.0)
                                            .show_value(false)
                                            .step_by(1.0),
                                    );
                                    ui.label(RichText::new(format!("{:.0}", self.font_size)).small());
                                    toolbar_divider(ui);
                                    ui.checkbox(&mut self.text_bg_pill, "Nền chữ");
                                }
                                Tool::Number => {
                                    ui_color_swatches(ui, &mut self.color);
                                    toolbar_divider(ui);
                                    ui.label(RichText::new("Số tiếp:").small().color(Color32::from_rgb(75, 85, 99)));
                                    if ui.small_button("-").clicked() && self.doc.next_number > 1 {
                                        self.doc.next_number -= 1;
                                    }
                                    ui.label(RichText::new(format!("{}", self.doc.next_number)).strong());
                                    if ui.small_button("+").clicked() {
                                        self.doc.next_number = self.doc.next_number.saturating_add(1);
                                    }
                                    if ui.small_button("Về 1").clicked() {
                                        self.doc.next_number = 1;
                                    }
                                    toolbar_divider(ui);
                                    ui.label(RichText::new("Cỡ").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.number_radius, 11.0..=30.0)
                                            .show_value(false)
                                            .step_by(1.0),
                                    );
                                }
                                Tool::Select => {
                                    if let Some(idx) = self.selected_idx {
                                        if ui.button("Xóa mục đang chọn (Del)").clicked() {
                                            self.doc.remove(idx);
                                            self.selected_idx = None;
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new("Click kéo để di chuyển  |  Double-click chữ để sửa  |  Del để xóa")
                                                .small()
                                                .color(Color32::from_rgb(75, 85, 99)),
                                        );
                                    }
                                    if !self.doc.annotations.is_empty() {
                                        toolbar_divider(ui);
                                        if ui.small_button("Xóa hết").clicked() {
                                            self.doc.clear();
                                            self.selected_idx = None;
                                        }
                                    }
                                }
                                Tool::Lens => {
                                    let mut do_rescan = false;
                                    let mut do_translate = false;
                                    let mut copy_choice: Option<(String, &'static str)> = None;

                                    if self.lens.ocr_busy {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new("Đang quét chữ...")
                                                .small()
                                                .color(Color32::from_rgb(0, 103, 192)),
                                        );
                                    } else {
                                        if self.lens.ocr_langs.len() > 1 {
                                            let prev_lang = self.lens.selected_ocr_lang.clone();
                                            egui::ComboBox::from_id_salt("lens_ocr_lang")
                                                .selected_text(if self.lens.selected_ocr_lang == "auto" {
                                                    "OCR: Tự động"
                                                } else {
                                                    self.lens.selected_ocr_lang.as_str()
                                                })
                                                .width(102.0)
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(
                                                        &mut self.lens.selected_ocr_lang,
                                                        "auto".to_string(),
                                                        "Tự động",
                                                    );
                                                    for (tag, name) in &self.lens.ocr_langs {
                                                        ui.selectable_value(
                                                            &mut self.lens.selected_ocr_lang,
                                                            tag.clone(),
                                                            format!("{tag} — {name}"),
                                                        );
                                                    }
                                                });
                                            if self.lens.selected_ocr_lang != prev_lang {
                                                do_rescan = true;
                                            }
                                        }

                                        let region_btn = egui::Button::new(
                                            RichText::new("Khoanh vùng")
                                                .small()
                                                .color(if self.lens.region_select_mode {
                                                    Color32::WHITE
                                                } else {
                                                    Color32::from_rgb(31, 41, 55)
                                                }),
                                        )
                                        .fill(if self.lens.region_select_mode {
                                            Color32::from_rgb(0, 103, 192)
                                        } else {
                                            Color32::from_rgb(243, 244, 246)
                                        })
                                        .corner_radius(CornerRadius::same(5))
                                        .min_size(vec2(78.0, 22.0));
                                        if ui
                                            .add(region_btn)
                                            .on_hover_text("Kéo khung trên ảnh để quét & dịch riêng 1 vùng (chính xác hơn trên ảnh lớn)")
                                            .clicked()
                                        {
                                            self.lens.region_select_mode = !self.lens.region_select_mode;
                                            if self.lens.region_select_mode {
                                                self.set_status("Kéo chuột trên ảnh để khoanh vùng cần quét chữ...", false);
                                            }
                                        }

                                        if self.lens.scan_region.is_some()
                                            && ui.small_button("Toàn ảnh").clicked()
                                        {
                                            self.lens.scan_region = None;
                                            self.lens.region_select_mode = false;
                                            do_rescan = true;
                                        } else if ui.small_button("Quét lại").clicked() {
                                            do_rescan = true;
                                        }

                                        let has_ocr = self
                                            .lens
                                            .ocr
                                            .as_ref()
                                            .map(|o| !o.lines.is_empty())
                                            .unwrap_or(false);

                                        if has_ocr {
                                            let has_sel = self.lens.has_selection();
                                            let copy_label = if has_sel {
                                                "Copy vùng chọn"
                                            } else {
                                                "Copy tất cả"
                                            };
                                            if ui.small_button(copy_label).clicked() {
                                                if let Some(sel) = self.lens.selected_text() {
                                                    copy_choice = Some((sel, "chữ đang chọn"));
                                                } else if let Some(ocr) = &self.lens.ocr {
                                                    copy_choice = Some((ocr.full_text.clone(), "toàn bộ chữ"));
                                                }
                                            }
                                            if has_sel && ui.small_button("Bỏ chọn").clicked() {
                                                self.lens.clear_selection();
                                            }

                                            toolbar_divider(ui);

                                            let target_display = TARGET_LANGS
                                                .iter()
                                                .find(|(code, _)| *code == self.lens.target_lang)
                                                .map(|(_, name)| *name)
                                                .unwrap_or("Tiếng Việt");
                                            egui::ComboBox::from_id_salt("lens_target_lang")
                                                .selected_text(format!("→ {target_display}"))
                                                .width(104.0)
                                                .show_ui(ui, |ui| {
                                                    for &(code, name) in TARGET_LANGS {
                                                        ui.selectable_value(
                                                            &mut self.lens.target_lang,
                                                            code.to_string(),
                                                            name,
                                                        );
                                                    }
                                                });

                                            if self.lens.translate_busy {
                                                ui.spinner();
                                                ui.label(
                                                    RichText::new("Đang dịch...")
                                                        .small()
                                                        .color(Color32::from_rgb(0, 103, 192)),
                                                );
                                            } else {
                                                let tr_btn = egui::Button::new(
                                                    RichText::new("Dịch ảnh")
                                                        .small()
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(Color32::from_rgb(0, 103, 192))
                                                .corner_radius(CornerRadius::same(5))
                                                .min_size(vec2(70.0, 22.0));
                                                if ui
                                                    .add(tr_btn)
                                                    .on_hover_text("Dịch toàn bộ chữ và hiển thị đè lên ảnh kiểu Google Lens")
                                                    .clicked()
                                                {
                                                    do_translate = true;
                                                }
                                            }

                                            if self.lens.translation.is_some() {
                                                ui.checkbox(
                                                    &mut self.lens.show_translate_overlay,
                                                    "Đè lên ảnh",
                                                );
                                            }

                                            toolbar_divider(ui);
                                            let panel_label = if self.lens.show_side_panel {
                                                "Ẩn bảng"
                                            } else {
                                                "Bảng chữ"
                                            };
                                            if ui.small_button(panel_label).clicked() {
                                                self.lens.show_side_panel = !self.lens.show_side_panel;
                                            }
                                        }
                                    }

                                    if let Some((txt, lbl)) = copy_choice {
                                        self.copy_text_to_clipboard(&txt, lbl);
                                    }
                                    if do_rescan {
                                        self.start_ocr(ctx);
                                    }
                                    if do_translate {
                                        self.start_translate(ctx, false);
                                    }
                                }
                            }
                        });
                    });
            });
    }

    fn ui_lens_side_panel(&mut self, ctx: &egui::Context) {
        if self.tool != Tool::Lens || !self.lens.show_side_panel || self.base_image.is_none() {
            return;
        }

        let mut do_translate_side = false;
        let mut copy_choice: Option<(String, &'static str)> = None;

        egui::SidePanel::right("lens_side_panel")
            .resizable(true)
            .default_width(310.0)
            .min_width(240.0)
            .max_width(480.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(250, 251, 253))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(220, 224, 232)))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Quét chữ & Dịch")
                            .size(14.5)
                            .strong()
                            .color(Color32::from_rgb(17, 24, 39)),
                    );
                    if let Some(ocr) = &self.lens.ocr {
                        ui.label(
                            RichText::new(format!("({})", ocr.language_tag))
                                .small()
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Ẩn bảng").clicked() {
                            self.lens.show_side_panel = false;
                        }
                    });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let heading = if self.lens.has_selection() {
                        "Chữ đang chọn"
                    } else {
                        "Chữ nhận diện"
                    };
                    ui.label(RichText::new(heading).small().strong().color(Color32::from_rgb(55, 65, 81)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Copy gốc").clicked() {
                            copy_choice = Some((self.lens.side_original_buf.clone(), "chữ gốc"));
                        }
                    });
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .id_salt("lens_orig_scroll")
                    .max_height(210.0)
                    .show(ui, |ui| {
                        ui.add_sized(
                            vec2(ui.available_width(), 150.0),
                            egui::TextEdit::multiline(&mut self.lens.side_original_buf)
                                .hint_text("Kéo chọn chữ trên ảnh hoặc gõ để dịch...")
                                .font(FontId::proportional(13.5)),
                        );
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let target_display = TARGET_LANGS
                        .iter()
                        .find(|(c, _)| *c == self.lens.target_lang)
                        .map(|(_, n)| *n)
                        .unwrap_or("Tiếng Việt");
                    let btn = egui::Button::new(
                        RichText::new(if self.lens.translate_busy {
                            "Đang dịch...".to_string()
                        } else {
                            format!("Dịch đoạn trên → {target_display}")
                        })
                        .size(12.5)
                        .strong()
                        .color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(0, 103, 192))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(ui.available_width(), 30.0));
                    if ui
                        .add_enabled(
                            !self.lens.translate_busy && !self.lens.side_original_buf.trim().is_empty(),
                            btn,
                        )
                        .clicked()
                    {
                        do_translate_side = true;
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let tr_title = if let Some(tr) = &self.lens.translation {
                        let src = tr.detected_lang.as_deref().unwrap_or("auto").to_uppercase();
                        format!("Bản dịch ({src} → {})", tr.target_lang.to_uppercase())
                    } else {
                        "Bản dịch".to_string()
                    };
                    ui.label(RichText::new(tr_title).small().strong().color(Color32::from_rgb(55, 65, 81)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.lens.side_translated_buf.trim().is_empty(),
                                egui::Button::new(RichText::new("Copy dịch").small()),
                            )
                            .clicked()
                        {
                            copy_choice = Some((self.lens.side_translated_buf.clone(), "bản dịch"));
                        }
                    });
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .id_salt("lens_trans_scroll")
                    .max_height(240.0)
                    .show(ui, |ui| {
                        ui.add_sized(
                            vec2(ui.available_width(), 170.0),
                            egui::TextEdit::multiline(&mut self.lens.side_translated_buf)
                                .hint_text("Bấm \"Dịch ảnh\" hoặc \"Dịch đoạn trên\" để xem bản dịch...")
                                .font(FontId::proportional(13.5)),
                        );
                    });

                ui.add_space(8.0);
                ui.label(
                    RichText::new("Mẹo: Tối ưu cho chữ Tiếng Anh. Với ảnh lớn, bấm \"Khoanh vùng\" để quét & dịch chính xác hơn.")
                        .size(11.0)
                        .color(Color32::from_rgb(107, 114, 128)),
                );
            });

        if let Some((txt, lbl)) = copy_choice {
            self.copy_text_to_clipboard(&txt, lbl);
        }
        if do_translate_side {
            self.start_translate(ctx, true);
        }
    }

    fn ui_statusbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("win11_statusbar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(245, 246, 248))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(224, 227, 232)))
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(img) = &self.base_image {
                        ui.label(
                            RichText::new(format!(
                                "{} x {} px  |  Đã tự copy ảnh gốc  |  Ctrl+C: Copy bản sửa & ẩn  |  Esc: Bỏ  |  Zoom {:.0}%",
                                img.width(),
                                img.height(),
                                self.zoom * 100.0
                            ))
                            .small()
                            .color(Color32::from_rgb(100, 116, 139)),
                        );
                        if (self.zoom - 1.0).abs() > 0.01 && ui.small_button("Vừa khung").clicked() {
                            self.zoom = 1.0;
                        }
                    } else {
                        ui.label(
                            RichText::new("PrtScr: Chụp nhanh mọi lúc  |  Ctrl+C: Copy vào Clipboard & ẩn  |  Esc: Bỏ")
                                .small()
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                    }

                    if let Some((msg, when, is_err)) = &self.status_msg {
                        if when.elapsed() < Duration::from_secs(5) {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let color = if *is_err {
                                    Color32::from_rgb(220, 38, 38)
                                } else {
                                    Color32::from_rgb(21, 128, 61)
                                };
                                ui.label(RichText::new(msg).small().strong().color(color));
                            });
                        }
                    }
                });
            });
    }

    fn ui_editor_canvas(&mut self, ctx: &egui::Context) {
        let mut canvas_rect = Rect::NOTHING;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::from_rgb(233, 236, 240)))
            .show(ctx, |ui| {
                canvas_rect = ui.max_rect();

                let Some(tex) = self.base_texture.clone() else {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(ui.available_height() * 0.28);
                            ui.heading(
                                RichText::new("Snipping Tool + Text & Số thứ tự")
                                    .size(22.0)
                                    .strong()
                                    .color(Color32::from_rgb(31, 41, 55)),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Phím tắt toàn cục: nhấn PrtScr để chụp bất cứ lúc nào  •  Ctrl+C copy & ẩn  •  Esc bỏ")
                                    .size(13.5)
                                    .color(Color32::from_rgb(100, 116, 139)),
                            );
                            ui.add_space(20.0);
                            ui.horizontal(|ui| {
                                ui.add_space((ui.available_width() - 320.0).max(0.0) * 0.5);
                                let b1 = egui::Button::new(
                                    RichText::new("+ Chụp vùng màn hình (Ctrl+N)")
                                        .size(14.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .min_size(vec2(210.0, 38.0))
                                .corner_radius(CornerRadius::same(7))
                                .fill(Color32::from_rgb(0, 103, 192));
                                if ui.add(b1).clicked() {
                                    self.pending_capture = true;
                                }
                                ui.add_space(8.0);
                                let b2 = egui::Button::new(
                                    RichText::new("Dán ảnh (Ctrl+V)")
                                        .size(14.0)
                                        .color(Color32::from_rgb(31, 41, 55)),
                                )
                                .min_size(vec2(120.0, 38.0))
                                .corner_radius(CornerRadius::same(7))
                                .fill(Color32::WHITE);
                                if ui.add(b2).clicked() {
                                    self.paste_from_clipboard(ctx);
                                }
                            });
                        });
                    });
                    return;
                };

                // Ctrl + Mouse Wheel zoom
                let scroll_delta = ctx.input(|i| {
                    if i.modifiers.matches_logically(Modifiers::COMMAND) {
                        i.raw_scroll_delta.y
                    } else {
                        0.0
                    }
                });
                if scroll_delta.abs() > 0.1 {
                    let factor = if scroll_delta > 0.0 { 1.12 } else { 0.89 };
                    self.zoom = (self.zoom * factor).clamp(0.25, 4.0);
                }

                // Leave clean headroom for floating sub-bar
                let top_pad = if self.show_subbar { 56.0 } else { 16.0 };
                let img_size = tex.size_vec2();
                let avail = ui.available_size();
                let fit_scale = ((avail.x - 32.0) / img_size.x)
                    .min((avail.y - top_pad - 20.0) / img_size.y)
                    .min(1.0)
                    .max(0.1);
                let scale = fit_scale * self.zoom;
                let disp_size = img_size * scale;

                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let canvas_w = avail.x.max(disp_size.x + 32.0);
                        let canvas_h = avail.y.max(disp_size.y + top_pad + 24.0);
                        let (outer_rect, _) =
                            ui.allocate_exact_size(vec2(canvas_w, canvas_h), Sense::hover());

                        let center_y = outer_rect.min.y + top_pad + (outer_rect.height() - top_pad) * 0.5;
                        let img_rect =
                            Rect::from_center_size(pos2(outer_rect.center().x, center_y), disp_size);

                        let resp = ui.interact(
                            img_rect.expand(8.0),
                            ui.id().with("snip_canvas"),
                            Sense::click_and_drag(),
                        );

                        let to_screen = |p: [f32; 2]| -> Pos2 {
                            pos2(img_rect.min.x + p[0] * scale, img_rect.min.y + p[1] * scale)
                        };
                        let to_image = |p: Pos2| -> [f32; 2] {
                            [
                                ((p.x - img_rect.min.x) / scale).clamp(0.0, img_size.x),
                                ((p.y - img_rect.min.y) / scale).clamp(0.0, img_size.y),
                            ]
                        };

                        let handle_tol = (10.0 / scale).max(7.0);
                        let hit_tol = (10.0 / scale).max(6.0);
                        if resp.hovered() {
                            let hover_img = resp.hover_pos().map(&to_image);
                            let icon = if self.tool == Tool::Crop {
                                if let (Some(hp), Some((cmin, cmax))) = (hover_img, self.crop_rect) {
                                    if let Some(h) = hit_test_rect_handle(cmin, cmax, hp, handle_tol * 1.2) {
                                        cursor_for_handle(h)
                                    } else if hp[0] >= cmin[0] && hp[0] <= cmax[0] && hp[1] >= cmin[1] && hp[1] <= cmax[1] {
                                        CursorIcon::Grab
                                    } else {
                                        CursorIcon::Crosshair
                                    }
                                } else {
                                    CursorIcon::Crosshair
                                }
                            } else if let (Some(hp), Some(idx)) = (hover_img, self.selected_idx) {
                                let can_manip = matches!(
                                    self.tool,
                                    Tool::Select | Tool::Shape(_) | Tool::Blur | Tool::Text | Tool::Number
                                );
                                if can_manip {
                                    if let Some(ann) = self.doc.annotations.get(idx) {
                                        if let Some(h) = ann.hit_test_handle(hp, handle_tol) {
                                            cursor_for_handle(h)
                                        } else if ann.hit_test(hp, hit_tol) {
                                            CursorIcon::Grab
                                        } else {
                                            default_tool_cursor(self.tool, self.lens.region_select_mode)
                                        }
                                    } else {
                                        default_tool_cursor(self.tool, self.lens.region_select_mode)
                                    }
                                } else {
                                    default_tool_cursor(self.tool, self.lens.region_select_mode)
                                }
                            } else {
                                default_tool_cursor(self.tool, self.lens.region_select_mode)
                            };
                            ctx.set_cursor_icon(icon);
                        }

                        // Soft drop shadow behind screenshot (Windows 11 Snipping Tool look)
                        ui.painter().rect_filled(
                            img_rect.translate(vec2(0.0, 2.0)).expand(2.0),
                            4.0,
                            Color32::from_rgba_unmultiplied(0, 0, 0, 22),
                        );

                        let painter = ui.painter().with_clip_rect(img_rect);
                        painter.image(
                            tex.id(),
                            img_rect,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        ui.painter().rect_stroke(
                            img_rect,
                            0.0,
                            Stroke::new(1.0_f32, Color32::from_rgb(200, 206, 214)),
                            StrokeKind::Outside,
                        );

                        self.handle_canvas_input(&resp, to_image, scale);

                        // Paint committed annotations
                        for (idx, ann) in self.doc.annotations.iter().enumerate() {
                            if let Some(active) = &self.active_text {
                                if active.editing_idx == Some(idx) {
                                    continue;
                                }
                            }
                            paint_annotation(&painter, ann, self.base_image.as_ref(), &to_screen, scale);

                            if self.selected_idx == Some(idx) {
                                let (bmin, bmax) = ann.bounds();
                                let srect =
                                    Rect::from_min_max(to_screen(bmin), to_screen(bmax)).expand(4.0);
                                let hpainter = ui.painter().with_clip_rect(img_rect.expand(10.0));
                                hpainter.rect_stroke(
                                    srect,
                                    3.0,
                                    Stroke::new(1.4_f32, Color32::from_rgb(0, 103, 192)),
                                    StrokeKind::Outside,
                                );
                                for (_, hpos) in ann.handles() {
                                    let sp = to_screen(hpos);
                                    hpainter.circle_filled(sp, 5.0, Color32::WHITE);
                                    hpainter.circle_stroke(
                                        sp,
                                        5.0,
                                        Stroke::new(1.8_f32, Color32::from_rgb(0, 103, 192)),
                                    );
                                }
                            }
                        }

                        // Paint live drag preview
                        if let Some(drag) = &self.drag {
                            match drag {
                                DragAction::NewRect { start, current } => {
                                    let (min, max) = normalize_rect(*start, *current);
                                    let preview = Annotation::Rect {
                                        min,
                                        max,
                                        color: self.color,
                                        stroke: self.stroke_size,
                                        filled: self.shape_filled,
                                    };
                                    paint_annotation(&painter, &preview, self.base_image.as_ref(), &to_screen, scale);
                                }
                                DragAction::NewOval { start, current } => {
                                    let (min, max) = normalize_rect(*start, *current);
                                    let preview = Annotation::Oval {
                                        min,
                                        max,
                                        color: self.color,
                                        stroke: self.stroke_size,
                                        filled: self.shape_filled,
                                    };
                                    paint_annotation(&painter, &preview, self.base_image.as_ref(), &to_screen, scale);
                                }
                                DragAction::NewLine { start, current } => {
                                    let preview = Annotation::Line {
                                        start: *start,
                                        end: *current,
                                        color: self.color,
                                        stroke: self.stroke_size,
                                    };
                                    paint_annotation(&painter, &preview, self.base_image.as_ref(), &to_screen, scale);
                                }
                                DragAction::NewArrow { start, current } => {
                                    let preview = Annotation::Arrow {
                                        start: *start,
                                        end: *current,
                                        color: self.color,
                                        stroke: self.stroke_size,
                                    };
                                    paint_annotation(&painter, &preview, self.base_image.as_ref(), &to_screen, scale);
                                }
                                DragAction::NewPen { points, color, stroke } => {
                                    let preview = Annotation::Pen {
                                        points: points.clone(),
                                        color: *color,
                                        stroke: *stroke,
                                    };
                                    paint_annotation(&painter, &preview, self.base_image.as_ref(), &to_screen, scale);
                                }
                                DragAction::NewBlur { start, current } => {
                                    let (min, max) = normalize_rect(*start, *current);
                                    let preview = Annotation::Blur {
                                        min,
                                        max,
                                        block_size: self.blur_block_size,
                                    };
                                    paint_annotation(&painter, &preview, self.base_image.as_ref(), &to_screen, scale);
                                    let srect = Rect::from_min_max(to_screen(min), to_screen(max));
                                    painter.rect_stroke(
                                        srect,
                                        0.0,
                                        Stroke::new(1.5_f32, Color32::from_rgb(0, 103, 192)),
                                        StrokeKind::Outside,
                                    );
                                }
                                DragAction::MoveSelected { .. }
                                | DragAction::ResizeSelected { .. }
                                | DragAction::Erase { .. }
                                | DragAction::CropHandle { .. }
                                | DragAction::CropMove { .. } => {}
                            }
                        }

                        // Paint Windows 11 Snipping Tool Crop overlay + 8 handles
                        if self.tool == Tool::Crop {
                            if let Some((cmin, cmax)) = self.crop_rect {
                                let crect = Rect::from_min_max(to_screen(cmin), to_screen(cmax));
                                let dim = Color32::from_rgba_unmultiplied(0, 0, 0, 125);
                                // 4 dim strips outside crop box
                                painter.rect_filled(
                                    Rect::from_min_max(img_rect.min, pos2(img_rect.max.x, crect.min.y)),
                                    0.0,
                                    dim,
                                );
                                painter.rect_filled(
                                    Rect::from_min_max(pos2(img_rect.min.x, crect.max.y), img_rect.max),
                                    0.0,
                                    dim,
                                );
                                painter.rect_filled(
                                    Rect::from_min_max(pos2(img_rect.min.x, crect.min.y), pos2(crect.min.x, crect.max.y)),
                                    0.0,
                                    dim,
                                );
                                painter.rect_filled(
                                    Rect::from_min_max(pos2(crect.max.x, crect.min.y), pos2(img_rect.max.x, crect.max.y)),
                                    0.0,
                                    dim,
                                );

                                let cpainter = ui.painter().with_clip_rect(img_rect.expand(10.0));
                                cpainter.rect_stroke(
                                    crect,
                                    0.0,
                                    Stroke::new(2.0_f32, Color32::WHITE),
                                    StrokeKind::Outside,
                                );
                                for (_, hpos) in rect_handles(cmin, cmax) {
                                    let sp = to_screen(hpos);
                                    let hbox = Rect::from_center_size(sp, vec2(10.0, 10.0));
                                    cpainter.rect_filled(hbox, 2.0, Color32::WHITE);
                                    cpainter.rect_stroke(
                                        hbox,
                                        2.0,
                                        Stroke::new(1.8_f32, Color32::from_rgb(0, 103, 192)),
                                        StrokeKind::Outside,
                                    );
                                }
                            }
                        }

                        // Paint Google Lens OCR highlights & translated text overlay
                        if self.tool == Tool::Lens {
                            let hover_img = resp.hover_pos().map(&to_image);
                            let hovered_orig = paint_lens_overlay(
                                &painter,
                                &self.lens,
                                &to_screen,
                                hover_img,
                                scale,
                            );
                            if let Some(orig_tip) = hovered_orig {
                                egui::show_tooltip_at_pointer(
                                    ctx,
                                    ui.layer_id(),
                                    egui::Id::new("lens_orig_tooltip"),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!("Gốc: {orig_tip}"))
                                                .size(12.5)
                                                .color(Color32::from_rgb(31, 41, 55)),
                                        );
                                    },
                                );
                            }
                        }

                        // Inline Vietnamese text editor popup
                        if let Some(active) = &mut self.active_text {
                            let screen_pos = to_screen(active.pos);
                            let mut should_commit = false;
                            let mut should_cancel = false;

                            let area_resp = egui::Area::new(egui::Id::new("inline_text_editor"))
                                .fixed_pos(screen_pos)
                                .order(egui::Order::Foreground)
                                .show(ctx, |ui| {
                                    egui::Frame::new()
                                        .fill(Color32::WHITE)
                                        .stroke(Stroke::new(1.5_f32, Color32::from_rgb(0, 103, 192)))
                                        .corner_radius(CornerRadius::same(8))
                                        .shadow(Shadow {
                                            offset: [0, 3],
                                            blur: 10,
                                            spread: 0,
                                            color: Color32::from_rgba_unmultiplied(0, 0, 0, 40),
                                        })
                                        .inner_margin(egui::Margin::same(8))
                                        .show(ui, |ui| {
                                            let te = egui::TextEdit::multiline(&mut active.text)
                                                .hint_text("Nhập chữ tiếng Việt... (Enter để lưu)")
                                                .font(FontId::proportional((self.font_size * scale).clamp(13.0, 36.0)))
                                                .desired_rows(1)
                                                .desired_width(240.0)
                                                .return_key(egui::KeyboardShortcut::new(
                                                    Modifiers::SHIFT,
                                                    Key::Enter,
                                                ));
                                            let r = ui.add(te);
                                            if active.just_opened {
                                                r.request_focus();
                                                active.just_opened = false;
                                            }
                                            if r.has_focus()
                                                && ui.input(|i| {
                                                    i.key_pressed(Key::Enter) && !i.modifiers.shift
                                                })
                                            {
                                                should_commit = true;
                                            }
                                            if ui.input(|i| i.key_pressed(Key::Escape)) {
                                                should_cancel = true;
                                            }
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                if ui.small_button("Lưu (Enter)").clicked() {
                                                    should_commit = true;
                                                }
                                                if ui.small_button("Hủy (Esc)").clicked() {
                                                    should_cancel = true;
                                                }
                                            });
                                        });
                                });

                            if !active.just_opened
                                && ctx.input(|i| i.pointer.any_pressed())
                                && !area_resp.response.contains_pointer()
                            {
                                should_commit = true;
                            }

                            if should_cancel {
                                self.active_text = None;
                            } else if should_commit {
                                self.commit_active_text();
                            }
                        }
                    });
            });

        self.ui_floating_subbar(ctx, canvas_rect);
    }

    fn handle_canvas_input(
        &mut self,
        resp: &egui::Response,
        to_image: impl Fn(Pos2) -> [f32; 2],
        scale: f32,
    ) {
        let hit_tol = (10.0 / scale).max(6.0);
        let handle_tol = (10.0 / scale).max(7.0);

        // Double-click existing text to edit
        if resp.double_clicked() && self.tool != Tool::Crop && self.tool != Tool::Eraser {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);
                if let Some(idx) = self.doc.hit_test_top(p, hit_tol) {
                    if let Annotation::Text { pos: tpos, text, .. } = &self.doc.annotations[idx] {
                        self.active_text = Some(ActiveTextInput {
                            pos: *tpos,
                            text: text.clone(),
                            editing_idx: Some(idx),
                            just_opened: true,
                        });
                        return;
                    }
                }
            }
        }

        // Single click tools: Eraser, Number stamp, Text placement, Select, Shape select
        if resp.clicked() && self.active_text.is_none() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);
                match self.tool {
                    Tool::Eraser => {
                        let mut snap = false;
                        self.erase_at(p, hit_tol * 1.2, &mut snap);
                        return;
                    }
                    Tool::Number => {
                        let idx = self.doc.add_number(p, self.color, self.number_radius);
                        self.selected_idx = Some(idx);
                        return;
                    }
                    Tool::Text => {
                        self.active_text = Some(ActiveTextInput {
                            pos: p,
                            text: String::new(),
                            editing_idx: None,
                            just_opened: true,
                        });
                        return;
                    }
                    Tool::Select => {
                        self.selected_idx = self.doc.hit_test_top(p, hit_tol);
                        return;
                    }
                    Tool::Shape(_) | Tool::Blur => {
                        self.selected_idx = self.doc.hit_test_top(p, hit_tol);
                        return;
                    }
                    Tool::Lens => {
                        if !self.lens.region_select_mode {
                            self.handle_lens_click(p);
                        }
                        return;
                    }
                    _ => {}
                }
            }
        }

        // Drag start
        if resp.drag_started() && self.active_text.is_none() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);

                // Priority 1: Crop mode handles / move
                if self.tool == Tool::Crop {
                    if let Some((cmin, cmax)) = self.crop_rect {
                        if let Some(h) = hit_test_rect_handle(cmin, cmax, p, handle_tol * 1.4) {
                            self.drag = Some(DragAction::CropHandle {
                                handle: h,
                                orig_min: cmin,
                                orig_max: cmax,
                            });
                        } else if p[0] >= cmin[0] && p[0] <= cmax[0] && p[1] >= cmin[1] && p[1] <= cmax[1] {
                            self.drag = Some(DragAction::CropMove { last_pos: p });
                        }
                    }
                    return;
                }

                // Priority 2: Resize or move the currently selected shape even without switching to Select!
                let can_manip = matches!(
                    self.tool,
                    Tool::Select | Tool::Shape(_) | Tool::Text | Tool::Number
                );
                if can_manip {
                    if let Some(idx) = self.selected_idx {
                        if let Some(ann) = self.doc.annotations.get(idx) {
                            if let Some(handle) = ann.hit_test_handle(p, handle_tol) {
                                let (orig_a, orig_b) = ann.resize_anchors();
                                self.drag = Some(DragAction::ResizeSelected {
                                    idx,
                                    handle,
                                    orig_a,
                                    orig_b,
                                    snapshot_taken: false,
                                });
                                return;
                            }
                            if ann.hit_test(p, hit_tol) {
                                self.drag = Some(DragAction::MoveSelected {
                                    idx,
                                    last_pos: p,
                                    snapshot_taken: false,
                                });
                                return;
                            }
                        }
                    }
                }

                match self.tool {
                    Tool::Shape(ShapeKind::Rect) => {
                        self.selected_idx = None;
                        self.drag = Some(DragAction::NewRect { start: p, current: p });
                    }
                    Tool::Shape(ShapeKind::Oval) => {
                        self.selected_idx = None;
                        self.drag = Some(DragAction::NewOval { start: p, current: p });
                    }
                    Tool::Shape(ShapeKind::Line) => {
                        self.selected_idx = None;
                        self.drag = Some(DragAction::NewLine { start: p, current: p });
                    }
                    Tool::Shape(ShapeKind::Arrow) => {
                        self.selected_idx = None;
                        self.drag = Some(DragAction::NewArrow { start: p, current: p });
                    }
                    Tool::Pen => {
                        self.selected_idx = None;
                        self.drag = Some(DragAction::NewPen {
                            points: vec![p],
                            color: self.color,
                            stroke: self.stroke_size,
                        });
                    }
                    Tool::Highlighter => {
                        self.selected_idx = None;
                        let mut c = self.highlighter_color;
                        c[3] = 110;
                        self.drag = Some(DragAction::NewPen {
                            points: vec![p],
                            color: c,
                            stroke: (self.stroke_size * 4.0).clamp(14.0, 36.0),
                        });
                    }
                    Tool::Eraser => {
                        let mut snap = false;
                        self.erase_at(p, hit_tol * 1.2, &mut snap);
                        self.drag = Some(DragAction::Erase { snapshot_taken: snap });
                    }
                    Tool::Blur => {
                        self.selected_idx = None;
                        self.drag = Some(DragAction::NewBlur { start: p, current: p });
                    }
                    Tool::Select => {
                        if let Some(idx) = self.doc.hit_test_top(p, hit_tol) {
                            self.selected_idx = Some(idx);
                            self.drag = Some(DragAction::MoveSelected {
                                idx,
                                last_pos: p,
                                snapshot_taken: false,
                            });
                        } else {
                            self.selected_idx = None;
                        }
                    }
                    Tool::Number | Tool::Text | Tool::Crop => {}
                    Tool::Lens => {
                        self.lens.drag_box = Some((p, p));
                        if !self.lens.region_select_mode {
                            self.update_lens_drag_selection(p, p);
                        }
                    }
                }
            }
        }

        // Dragging
        if resp.dragged() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);
                if self.tool == Tool::Lens {
                    if let Some((start, current)) = &mut self.lens.drag_box {
                        *current = p;
                        if !self.lens.region_select_mode {
                            let s = *start;
                            self.update_lens_drag_selection(s, p);
                        }
                    }
                }
                let mut erase_snap: Option<bool> = None;
                if let Some(drag) = &mut self.drag {
                    match drag {
                        DragAction::NewRect { current, .. }
                        | DragAction::NewOval { current, .. }
                        | DragAction::NewLine { current, .. }
                        | DragAction::NewArrow { current, .. }
                        | DragAction::NewBlur { current, .. } => {
                            *current = p;
                        }
                        DragAction::NewPen { points, .. } => {
                            let far_enough = points
                                .last()
                                .map(|last| (last[0] - p[0]).hypot(last[1] - p[1]) >= 2.0)
                                .unwrap_or(true);
                            if far_enough {
                                points.push(p);
                            }
                        }
                        DragAction::MoveSelected {
                            idx,
                            last_pos,
                            snapshot_taken,
                        } => {
                            let dx = p[0] - last_pos[0];
                            let dy = p[1] - last_pos[1];
                            if dx.abs() > 0.01 || dy.abs() > 0.01 {
                                if !*snapshot_taken {
                                    self.doc.snapshot();
                                    *snapshot_taken = true;
                                }
                                if let Some(ann) = self.doc.annotations.get_mut(*idx) {
                                    ann.translate(dx, dy);
                                }
                                *last_pos = p;
                            }
                        }
                        DragAction::ResizeSelected {
                            idx,
                            handle,
                            orig_a,
                            orig_b,
                            snapshot_taken,
                        } => {
                            if !*snapshot_taken {
                                self.doc.snapshot();
                                *snapshot_taken = true;
                            }
                            if let Some(ann) = self.doc.annotations.get_mut(*idx) {
                                ann.apply_handle_drag(*handle, *orig_a, *orig_b, p);
                            }
                        }
                        DragAction::Erase { snapshot_taken } => {
                            erase_snap = Some(*snapshot_taken);
                        }
                        DragAction::CropHandle {
                            handle,
                            orig_min,
                            orig_max,
                        } => {
                            let (nmin, nmax) =
                                resize_rect_from_handle(*orig_min, *orig_max, *handle, p, 16.0);
                            if let Some(img) = &self.base_image {
                                let bw = img.width() as f32;
                                let bh = img.height() as f32;
                                self.crop_rect = Some((
                                    [nmin[0].clamp(0.0, bw), nmin[1].clamp(0.0, bh)],
                                    [nmax[0].clamp(0.0, bw), nmax[1].clamp(0.0, bh)],
                                ));
                            }
                        }
                        DragAction::CropMove { last_pos } => {
                            let dx = p[0] - last_pos[0];
                            let dy = p[1] - last_pos[1];
                            if let (Some((cmin, cmax)), Some(img)) = (self.crop_rect, &self.base_image) {
                                let bw = img.width() as f32;
                                let bh = img.height() as f32;
                                let w = cmax[0] - cmin[0];
                                let h = cmax[1] - cmin[1];
                                let nx0 = (cmin[0] + dx).clamp(0.0, (bw - w).max(0.0));
                                let ny0 = (cmin[1] + dy).clamp(0.0, (bh - h).max(0.0));
                                self.crop_rect = Some(([nx0, ny0], [nx0 + w, ny0 + h]));
                            }
                            *last_pos = p;
                        }
                    }
                }
                if let Some(mut snap) = erase_snap {
                    self.erase_at(p, hit_tol * 1.2, &mut snap);
                    if let Some(DragAction::Erase { snapshot_taken }) = &mut self.drag {
                        *snapshot_taken = snap;
                    }
                }
            }
        }

        // Drag end -> commit shape
        if resp.drag_stopped() {
            if self.tool == Tool::Lens {
                if let Some((a, b)) = self.lens.drag_box.take() {
                    if self.lens.region_select_mode {
                        let (min, max) = normalize_rect(a, b);
                        if (max[0] - min[0]) >= 12.0 && (max[1] - min[1]) >= 12.0 {
                            self.lens.scan_region = Some([
                                min[0].floor().max(0.0) as u32,
                                min[1].floor().max(0.0) as u32,
                                max[0].ceil().max(1.0) as u32,
                                max[1].ceil().max(1.0) as u32,
                            ]);
                            self.lens.region_select_mode = false;
                            self.lens.auto_scan_pending = true;
                        }
                    } else {
                        self.lens.sync_side_original();
                    }
                }
            }
            if let Some(drag) = self.drag.take() {
                match drag {
                    DragAction::NewRect { start, current } => {
                        let (min, max) = normalize_rect(start, current);
                        if (max[0] - min[0]) >= 4.0 && (max[1] - min[1]) >= 4.0 {
                            self.doc.push(Annotation::Rect {
                                min,
                                max,
                                color: self.color,
                                stroke: self.stroke_size,
                                filled: self.shape_filled,
                            });
                            self.selected_idx = Some(self.doc.annotations.len() - 1);
                        }
                    }
                    DragAction::NewOval { start, current } => {
                        let (min, max) = normalize_rect(start, current);
                        if (max[0] - min[0]) >= 4.0 && (max[1] - min[1]) >= 4.0 {
                            self.doc.push(Annotation::Oval {
                                min,
                                max,
                                color: self.color,
                                stroke: self.stroke_size,
                                filled: self.shape_filled,
                            });
                            self.selected_idx = Some(self.doc.annotations.len() - 1);
                        }
                    }
                    DragAction::NewLine { start, current } => {
                        if (current[0] - start[0]).hypot(current[1] - start[1]) >= 6.0 {
                            self.doc.push(Annotation::Line {
                                start,
                                end: current,
                                color: self.color,
                                stroke: self.stroke_size,
                            });
                            self.selected_idx = Some(self.doc.annotations.len() - 1);
                        }
                    }
                    DragAction::NewArrow { start, current } => {
                        if (current[0] - start[0]).hypot(current[1] - start[1]) >= 8.0 {
                            self.doc.push(Annotation::Arrow {
                                start,
                                end: current,
                                color: self.color,
                                stroke: self.stroke_size,
                            });
                            self.selected_idx = Some(self.doc.annotations.len() - 1);
                        }
                    }
                    DragAction::NewPen { points, color, stroke } => {
                        if points.len() >= 2 {
                            self.doc.push(Annotation::Pen { points, color, stroke });
                            self.selected_idx = Some(self.doc.annotations.len() - 1);
                        }
                    }
                    DragAction::NewBlur { start, current } => {
                        let (min, max) = normalize_rect(start, current);
                        if (max[0] - min[0]) >= 6.0 && (max[1] - min[1]) >= 6.0 {
                            self.doc.push(Annotation::Blur {
                                min,
                                max,
                                block_size: self.blur_block_size,
                            });
                            self.selected_idx = Some(self.doc.annotations.len() - 1);
                        }
                    }
                    DragAction::MoveSelected { .. }
                    | DragAction::ResizeSelected { .. }
                    | DragAction::Erase { .. }
                    | DragAction::CropHandle { .. }
                    | DragAction::CropMove { .. } => {}
                }
            }
        }
    }

    fn handle_lens_click(&mut self, p: [f32; 2]) {
        let Some(ocr) = &self.lens.ocr else {
            return;
        };
        let mut hit_line = None;
        for (li, line) in ocr.lines.iter().enumerate() {
            let r = line.rect;
            if p[0] >= r[0] - 4.0 && p[0] <= r[2] + 4.0 && p[1] >= r[1] - 4.0 && p[1] <= r[3] + 4.0 {
                hit_line = Some(li);
                break;
            }
        }

        if let Some(li) = hit_line {
            if let Some(sel_line) = self.lens.selected_words.get_mut(li) {
                let all_selected = sel_line.iter().all(|&b| b);
                sel_line.fill(!all_selected);
            }
            self.lens.sync_side_original();
        } else {
            self.lens.clear_selection();
        }
    }

    fn update_lens_drag_selection(&mut self, start: [f32; 2], current: [f32; 2]) {
        let Some(ocr) = &self.lens.ocr else {
            return;
        };
        let (min, max) = normalize_rect(start, current);
        for (li, line) in ocr.lines.iter().enumerate() {
            let Some(sel_line) = self.lens.selected_words.get_mut(li) else {
                continue;
            };
            for (wi, word) in line.words.iter().enumerate() {
                let wr = word.rect;
                let intersects =
                    wr[2] >= min[0] && wr[0] <= max[0] && wr[3] >= min[1] && wr[1] <= max[1];
                if let Some(slot) = sel_line.get_mut(wi) {
                    *slot = intersects;
                }
            }
        }
    }

    fn ui_overlay(&mut self, ctx: &egui::Context) {
        let cancel = ctx.input(|i| {
            i.key_pressed(Key::Escape) || i.pointer.button_pressed(egui::PointerButton::Secondary)
        });
        if cancel {
            self.exit_overlay_to_editor(ctx);
            if self.base_image.is_none() {
                hotkey::hide_to_background(self.hwnd);
            } else {
                self.set_status("Đã hủy chụp màn hình.", false);
            }
            return;
        }

        let mut finished_crop: Option<RgbaImage> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let Mode::Overlay(ov) = &mut self.mode else {
                    return;
                };
                let full_rect = ui.max_rect();
                let resp = ui.allocate_rect(full_rect, Sense::click_and_drag());
                ctx.set_cursor_icon(CursorIcon::Crosshair);

                let painter = ui.painter();
                painter.image(
                    ov.texture.id(),
                    full_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                painter.rect_filled(full_rect, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 110));

                if resp.drag_started() {
                    ov.drag_start = resp.interact_pointer_pos();
                    ov.drag_current = ov.drag_start;
                }
                if resp.dragged() {
                    ov.drag_current = resp.interact_pointer_pos();
                }

                if let (Some(a), Some(b)) = (ov.drag_start, ov.drag_current) {
                    let sel = Rect::from_two_pos(a, b).intersect(full_rect);
                    if sel.width() >= 2.0 && sel.height() >= 2.0 {
                        let u0 = (sel.min.x - full_rect.min.x) / full_rect.width();
                        let v0 = (sel.min.y - full_rect.min.y) / full_rect.height();
                        let u1 = (sel.max.x - full_rect.min.x) / full_rect.width();
                        let v1 = (sel.max.y - full_rect.min.y) / full_rect.height();
                        painter.image(
                            ov.texture.id(),
                            sel,
                            Rect::from_min_max(pos2(u0, v0), pos2(u1, v1)),
                            Color32::WHITE,
                        );
                        painter.rect_stroke(
                            sel,
                            0.0,
                            Stroke::new(2.0_f32, Color32::WHITE),
                            StrokeKind::Outside,
                        );

                        let px_w = ((u1 - u0) * ov.capture.width as f32).round() as u32;
                        let px_h = ((v1 - v0) * ov.capture.height as f32).round() as u32;
                        let badge_pos = pos2(sel.min.x, (sel.min.y - 26.0).max(8.0));
                        let label = format!(" {px_w} x {px_h} ");
                        let galley =
                            painter.layout_no_wrap(label, FontId::proportional(13.0), Color32::WHITE);
                        let bg_rect = Rect::from_min_size(badge_pos, galley.size() + vec2(8.0, 4.0));
                        painter.rect_filled(bg_rect, 4.0, Color32::from_rgba_unmultiplied(17, 24, 39, 220));
                        painter.galley(badge_pos + vec2(4.0, 2.0), galley, Color32::WHITE);

                        if resp.drag_stopped() && px_w >= 8 && px_h >= 8 {
                            let cx = (u0 * ov.capture.width as f32).round().max(0.0) as u32;
                            let cy = (v0 * ov.capture.height as f32).round().max(0.0) as u32;
                            let cw = px_w.min(ov.capture.width.saturating_sub(cx)).max(1);
                            let ch = px_h.min(ov.capture.height.saturating_sub(cy)).max(1);
                            finished_crop = Some(ov.capture.image.view(cx, cy, cw, ch).to_image());
                        }
                    }
                } else {
                    // Subtle cursor alignment guides
                    if let Some(p) = ctx.input(|i| i.pointer.hover_pos()) {
                        let guide = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 90));
                        painter.line_segment([pos2(full_rect.min.x, p.y), pos2(full_rect.max.x, p.y)], guide);
                        painter.line_segment([pos2(p.x, full_rect.min.y), pos2(p.x, full_rect.max.y)], guide);
                    }

                    let banner = "Kéo chuột để chọn vùng cần chụp   |   ESC hoặc Chuột phải để hủy";
                    let galley = painter.layout_no_wrap(
                        banner.to_string(),
                        FontId::proportional(14.0),
                        Color32::from_rgb(17, 24, 39),
                    );
                    let pos = pos2(full_rect.center().x - galley.size().x * 0.5, 22.0);
                    let bg = Rect::from_min_size(pos - vec2(16.0, 8.0), galley.size() + vec2(32.0, 16.0));
                    painter.rect_filled(bg, 8.0, Color32::from_rgba_unmultiplied(255, 255, 255, 242));
                    painter.galley(pos, galley, Color32::from_rgb(17, 24, 39));
                }
            });

        if let Some(cropped) = finished_crop {
            let (w, h) = (cropped.width(), cropped.height());
            let auto_copy_res = write_image_to_clipboard(&cropped);
            self.exit_overlay_to_editor(ctx);
            self.load_image(ctx, cropped);
            match auto_copy_res {
                Ok(()) => self.set_status(
                    format!("Đã chụp {w}x{h} px và tự copy vào Clipboard — sửa xong bấm Ctrl+C để copy bản mới"),
                    false,
                ),
                Err(e) => self.set_status(format!("Đã chụp {w}x{h} px ({e})"), true),
            }
        }
    }
}

impl eframe::App for SnipApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.hwnd.is_none() {
            if let Some(h) = extract_hwnd(frame) {
                self.hwnd = Some(h);
                let (tx, rx) = mpsc::channel();
                self.hotkey_tx = Some(tx.clone());
                self.hotkey_rx = Some(rx);
                hotkey::spawn_global_listener(h, self.trigger_event.take(), tx, ctx.clone());
                if self.start_hidden {
                    self.start_hidden = false;
                    hotkey::hide_to_background(Some(h));
                }
            }
        }

        // If user clicks [X] while editing a screenshot, hide to background so PrtScr keeps working.
        // Clicking [X] on the empty home screen (or Ctrl+Q) exits the app completely.
        if ctx.input(|i| i.viewport().close_requested()) && self.base_image.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.discard_and_hide();
            return;
        }

        // Check global hotkey (Alt+Shift+S) or re-click icon trigger
        let mut incoming_capture: Option<Result<ScreenCapture, String>> = None;
        if let Some(rx) = &self.hotkey_rx {
            while let Ok(res) = rx.try_recv() {
                incoming_capture = Some(res);
            }
        }
        if let Some(res) = incoming_capture {
            self.commit_active_text();
            match res {
                Ok(cap) => self.enter_overlay(ctx, cap),
                Err(err) => {
                    self.exit_overlay_to_editor(ctx);
                    self.set_status(err, true);
                }
            }
        }

        if self.pending_capture {
            self.pending_capture = false;
            self.do_capture_now(ctx, self.hwnd);
        }

        self.poll_lens_jobs(ctx);

        match self.mode {
            Mode::Overlay(_) => {
                self.ui_overlay(ctx);
            }
            Mode::Editor => {
                self.handle_shortcuts(ctx);
                self.ui_toolbar(ctx);
                self.ui_statusbar(ctx);
                self.ui_lens_side_panel(ctx);
                self.ui_editor_canvas(ctx);
            }
        }
    }
}

// ----------------- UI Helper Widgets & Crisp Vector Icons -----------------

fn toolbar_divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, 22.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, 0.0, Color32::from_rgb(212, 217, 225));
}

fn ui_color_swatches(ui: &mut egui::Ui, current: &mut [u8; 4]) {
    for (name, rgba) in PALETTE {
        let col = c32(*rgba);
        let active = *current == *rgba;
        let (rect, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
        let center = rect.center();
        ui.painter()
            .circle_filled(center, if active { 7.5 } else { 6.5 }, col);
        // Subtle ring on white swatch so it's visible on white sub-toolbar
        if rgba[0] > 235 && rgba[1] > 235 && rgba[2] > 235 {
            ui.painter()
                .circle_stroke(center, 7.0, Stroke::new(1.0_f32, Color32::from_rgb(180, 186, 196)));
        }
        if active {
            ui.painter().circle_stroke(
                center,
                9.2,
                Stroke::new(1.8_f32, Color32::from_rgb(0, 103, 192)),
            );
        }
        if resp.on_hover_text(*name).clicked() {
            *current = *rgba;
        }
    }
}

fn icon_button(
    ui: &mut egui::Ui,
    active: bool,
    tooltip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 32.0), Sense::click());
    let bg = if active {
        Color32::from_rgb(224, 238, 255)
    } else if resp.hovered() {
        Color32::from_rgb(232, 235, 240)
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 6.0, bg);
    }
    if active {
        // Fluent blue bottom indicator bar
        let bar = Rect::from_min_max(
            pos2(rect.center().x - 8.0, rect.max.y - 2.5),
            pos2(rect.center().x + 8.0, rect.max.y),
        );
        ui.painter()
            .rect_filled(bar, 1.5, Color32::from_rgb(0, 103, 192));
    }
    let fg = if active {
        Color32::from_rgb(0, 88, 168)
    } else {
        Color32::from_rgb(45, 52, 64)
    };
    draw(ui.painter(), rect.shrink(7.0), fg);
    resp.on_hover_text(tooltip)
}

fn icon_button_enabled(
    ui: &mut egui::Ui,
    enabled: bool,
    tooltip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 32.0), sense);
    if enabled && resp.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, Color32::from_rgb(232, 235, 240));
    }
    let fg = if enabled {
        Color32::from_rgb(45, 52, 64)
    } else {
        Color32::from_rgb(176, 182, 192)
    };
    draw(ui.painter(), rect.shrink(7.0), fg);
    resp.on_hover_text(tooltip)
}

fn draw_icon_cursor(p: &egui::Painter, r: Rect, fg: Color32) {
    let pts = vec![
        pos2(r.min.x + 3.0, r.min.y + 1.0),
        pos2(r.min.x + 3.0, r.max.y - 2.0),
        pos2(r.center().x - 1.0, r.center().y + 2.0),
        pos2(r.max.x - 2.0, r.center().y + 2.0),
    ];
    p.add(Shape::convex_polygon(pts, fg, Stroke::NONE));
}

fn draw_icon_pen(p: &egui::Painter, r: Rect, fg: Color32, ink: Color32) {
    let s = Stroke::new(1.8_f32, fg);
    p.line_segment([pos2(r.min.x + 2.0, r.max.y - 2.0), pos2(r.max.x - 2.0, r.min.y + 2.0)], s);
    p.circle_filled(pos2(r.max.x - 3.0, r.max.y - 3.0), 3.2, ink);
}

fn draw_icon_highlighter(p: &egui::Painter, r: Rect, fg: Color32, ink: Color32) {
    p.rect_filled(
        Rect::from_min_max(pos2(r.min.x + 1.0, r.max.y - 4.0), pos2(r.max.x - 1.0, r.max.y - 1.0)),
        1.0,
        ink,
    );
    p.line_segment(
        [pos2(r.min.x + 4.0, r.max.y - 5.0), pos2(r.max.x - 3.0, r.min.y + 2.0)],
        Stroke::new(3.2_f32, fg),
    );
}

fn draw_icon_shapes(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.5_f32, fg);
    let sq = Rect::from_min_size(pos2(r.min.x + 1.0, r.min.y + 1.0), vec2(10.0, 10.0));
    p.rect_stroke(sq, 1.5, s, StrokeKind::Middle);
    p.circle_stroke(pos2(r.max.x - 5.5, r.max.y - 5.5), 5.0, s);
}

fn draw_icon_text(p: &egui::Painter, r: Rect, fg: Color32) {
    p.text(r.center(), Align2::CENTER_CENTER, "T", FontId::proportional(17.0), fg);
}

fn draw_icon_number(p: &egui::Painter, r: Rect, badge_color: Color32, next_num: u32) {
    let c = r.center();
    let rad = r.width().min(r.height()) * 0.48;
    p.circle_filled(c, rad, badge_color);
    let tc = contrast_text_color([badge_color.r(), badge_color.g(), badge_color.b(), 255]);
    p.text(
        c,
        Align2::CENTER_CENTER,
        next_num.to_string(),
        FontId::proportional(11.5),
        c32(tc),
    );
}

fn draw_icon_rect(p: &egui::Painter, r: Rect, fg: Color32) {
    p.rect_stroke(r.shrink(1.5), 1.5, Stroke::new(1.7_f32, fg), StrokeKind::Middle);
}

fn draw_icon_oval(p: &egui::Painter, r: Rect, fg: Color32) {
    p.circle_stroke(r.center(), r.width().min(r.height()) * 0.42, Stroke::new(1.7_f32, fg));
}

fn draw_icon_line(p: &egui::Painter, r: Rect, fg: Color32) {
    p.line_segment(
        [pos2(r.min.x + 2.0, r.max.y - 2.0), pos2(r.max.x - 2.0, r.min.y + 2.0)],
        Stroke::new(1.8_f32, fg),
    );
}

fn draw_icon_arrow(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.8_f32, fg);
    let tip = pos2(r.max.x - 2.0, r.min.y + 2.0);
    p.line_segment([pos2(r.min.x + 2.0, r.max.y - 2.0), tip], s);
    p.line_segment([tip, pos2(tip.x - 6.0, tip.y)], s);
    p.line_segment([tip, pos2(tip.x, tip.y + 6.0)], s);
}

fn draw_icon_undo(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.7_f32, fg);
    let mid_y = r.center().y - 1.0;
    p.line_segment([pos2(r.min.x + 2.0, mid_y), pos2(r.max.x - 3.0, mid_y)], s);
    p.line_segment([pos2(r.min.x + 2.0, mid_y), pos2(r.min.x + 6.0, mid_y - 4.0)], s);
    p.line_segment([pos2(r.min.x + 2.0, mid_y), pos2(r.min.x + 6.0, mid_y + 4.0)], s);
    p.line_segment([pos2(r.max.x - 3.0, mid_y), pos2(r.max.x - 3.0, r.max.y - 3.0)], s);
}

fn draw_icon_redo(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.7_f32, fg);
    let mid_y = r.center().y - 1.0;
    p.line_segment([pos2(r.min.x + 3.0, mid_y), pos2(r.max.x - 2.0, mid_y)], s);
    p.line_segment([pos2(r.max.x - 2.0, mid_y), pos2(r.max.x - 6.0, mid_y - 4.0)], s);
    p.line_segment([pos2(r.max.x - 2.0, mid_y), pos2(r.max.x - 6.0, mid_y + 4.0)], s);
    p.line_segment([pos2(r.min.x + 3.0, mid_y), pos2(r.min.x + 3.0, r.max.y - 3.0)], s);
}

fn draw_icon_save(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.5_f32, fg);
    p.rect_stroke(r.shrink(1.0), 2.0, s, StrokeKind::Middle);
    p.rect_stroke(
        Rect::from_min_max(pos2(r.min.x + 4.0, r.min.y + 1.0), pos2(r.max.x - 4.0, r.min.y + 6.5)),
        0.5,
        s,
        StrokeKind::Middle,
    );
    p.rect_stroke(
        Rect::from_min_max(pos2(r.min.x + 4.0, r.max.y - 6.5), pos2(r.max.x - 4.0, r.max.y - 1.0)),
        0.5,
        s,
        StrokeKind::Middle,
    );
}

fn draw_icon_paste(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.5_f32, fg);
    let board = Rect::from_min_max(pos2(r.min.x + 2.0, r.min.y + 3.0), pos2(r.max.x - 2.0, r.max.y - 1.0));
    p.rect_stroke(board, 2.0, s, StrokeKind::Middle);
    let clip = Rect::from_min_max(pos2(r.center().x - 3.5, r.min.y + 1.0), pos2(r.center().x + 3.5, r.min.y + 4.5));
    p.rect_filled(clip, 1.0, fg);
}

fn write_image_to_clipboard(img: &RgbaImage) -> Result<(), String> {
    let data = ImageData {
        width: img.width() as usize,
        height: img.height() as usize,
        bytes: img.as_raw().as_slice().into(),
    };
    Clipboard::new()
        .and_then(|mut cb| cb.set_image(data))
        .map_err(|e| format!("Lỗi copy Clipboard: {e}"))
}

fn cursor_for_handle(h: ResizeHandle) -> CursorIcon {
    match h {
        ResizeHandle::TopLeft | ResizeHandle::BottomRight => CursorIcon::ResizeNwSe,
        ResizeHandle::TopRight | ResizeHandle::BottomLeft => CursorIcon::ResizeNeSw,
        ResizeHandle::Top | ResizeHandle::Bottom => CursorIcon::ResizeVertical,
        ResizeHandle::Left | ResizeHandle::Right => CursorIcon::ResizeHorizontal,
        ResizeHandle::LineStart | ResizeHandle::LineEnd => CursorIcon::Grab,
    }
}

fn default_tool_cursor(tool: Tool, lens_region_mode: bool) -> CursorIcon {
    match tool {
        Tool::Select => CursorIcon::Default,
        Tool::Text => CursorIcon::Text,
        Tool::Lens => {
            if lens_region_mode {
                CursorIcon::Crosshair
            } else {
                CursorIcon::Text
            }
        }
        _ => CursorIcon::Crosshair,
    }
}

fn draw_icon_eraser(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.6_f32, fg);
    // Slanted parallelogram eraser body + bottom baseline
    let pts = vec![
        pos2(r.min.x + 6.0, r.min.y + 3.0),
        pos2(r.max.x - 2.0, r.min.y + 3.0),
        pos2(r.max.x - 6.0, r.max.y - 3.0),
        pos2(r.min.x + 2.0, r.max.y - 3.0),
    ];
    p.add(Shape::convex_polygon(pts, Color32::TRANSPARENT, s));
    p.line_segment(
        [pos2(r.min.x + 2.0, r.max.y - 2.0), pos2(r.max.x - 1.0, r.max.y - 2.0)],
        s,
    );
}

fn draw_icon_crop(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.7_f32, fg);
    // Top-left to bottom-right overlapping L-brackets (classic crop icon)
    p.line_segment([pos2(r.min.x + 4.0, r.min.y + 1.0), pos2(r.min.x + 4.0, r.max.y - 4.0)], s);
    p.line_segment([pos2(r.min.x + 4.0, r.max.y - 4.0), pos2(r.max.x - 1.0, r.max.y - 4.0)], s);
    p.line_segment([pos2(r.min.x + 1.0, r.min.y + 4.0), pos2(r.max.x - 4.0, r.min.y + 4.0)], s);
    p.line_segment([pos2(r.max.x - 4.0, r.min.y + 4.0), pos2(r.max.x - 4.0, r.max.y - 1.0)], s);
}

fn draw_icon_blur(p: &egui::Painter, r: Rect, fg: Color32) {
    // Crisp 3x3 mosaic checkerboard icon for Blur / Redact
    let cell_w = (r.width() - 2.0) / 3.0;
    let cell_h = (r.height() - 2.0) / 3.0;
    let soft = Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 85);
    for row in 0..3 {
        for col in 0..3 {
            let x0 = r.min.x + 1.0 + col as f32 * cell_w;
            let y0 = r.min.y + 1.0 + row as f32 * cell_h;
            let cell = Rect::from_min_size(pos2(x0, y0), vec2(cell_w - 0.8, cell_h - 0.8));
            let fill = if (row + col) % 2 == 0 { fg } else { soft };
            p.rect_filled(cell, 1.0, fill);
        }
    }
}

fn draw_icon_lens(p: &egui::Painter, r: Rect, fg: Color32) {
    let s = Stroke::new(1.7_f32, fg);
    let c = 5.0;
    p.line_segment([pos2(r.min.x + 1.0, r.min.y + 1.0 + c), pos2(r.min.x + 1.0, r.min.y + 1.0)], s);
    p.line_segment([pos2(r.min.x + 1.0, r.min.y + 1.0), pos2(r.min.x + 1.0 + c, r.min.y + 1.0)], s);
    p.line_segment([pos2(r.max.x - 1.0 - c, r.min.y + 1.0), pos2(r.max.x - 1.0, r.min.y + 1.0)], s);
    p.line_segment([pos2(r.max.x - 1.0, r.min.y + 1.0), pos2(r.max.x - 1.0, r.min.y + 1.0 + c)], s);
    p.line_segment([pos2(r.min.x + 1.0, r.max.y - 1.0 - c), pos2(r.min.x + 1.0, r.max.y - 1.0)], s);
    p.line_segment([pos2(r.min.x + 1.0, r.max.y - 1.0), pos2(r.min.x + 1.0 + c, r.max.y - 1.0)], s);
    p.line_segment([pos2(r.max.x - 1.0 - c, r.max.y - 1.0), pos2(r.max.x - 1.0, r.max.y - 1.0)], s);
    p.line_segment([pos2(r.max.x - 1.0, r.max.y - 1.0 - c), pos2(r.max.x - 1.0, r.max.y - 1.0)], s);
    p.text(r.center(), Align2::CENTER_CENTER, "A", FontId::proportional(11.5), fg);
}

fn paint_lens_overlay(
    painter: &egui::Painter,
    lens: &LensState,
    to_screen: &impl Fn([f32; 2]) -> Pos2,
    hover_img: Option<[f32; 2]>,
    scale: f32,
) -> Option<String> {
    let mut hovered_original: Option<String> = None;

    // Show active Google Lens crop region frame if user scanned a sub-region
    if let Some([rx0, ry0, rx1, ry1]) = lens.scan_region {
        let rrect = Rect::from_min_max(
            to_screen([rx0 as f32, ry0 as f32]),
            to_screen([rx1 as f32, ry1 as f32]),
        );
        painter.rect_stroke(
            rrect,
            4.0,
            Stroke::new(1.8_f32, Color32::from_rgb(66, 133, 244)),
            StrokeKind::Outside,
        );
    }

    // Show live region-selection box while dragging in Khoanh vùng mode
    if lens.region_select_mode {
        if let Some((a, b)) = lens.drag_box {
            let (min, max) = normalize_rect(a, b);
            let drect = Rect::from_min_max(to_screen(min), to_screen(max));
            painter.rect_filled(drect, 4.0, Color32::from_rgba_unmultiplied(66, 133, 244, 35));
            painter.rect_stroke(
                drect,
                4.0,
                Stroke::new(2.0_f32, Color32::from_rgb(26, 115, 232)),
                StrokeKind::Outside,
            );
        }
        return None;
    }

    let ocr = lens.ocr.as_ref()?;

    // Mode A: Google Lens live translation overlay directly over original text boxes
    if lens.show_translate_overlay {
        if let Some(tr) = &lens.translation {
            for (line, translated) in ocr.lines.iter().zip(tr.line_translations.iter()) {
                if translated.is_empty() {
                    continue;
                }
                let r = line.rect;
                let srect = Rect::from_min_max(to_screen([r[0], r[1]]), to_screen([r[2], r[3]]))
                    .expand2(vec2(3.0, 1.5));

                let is_hovered = hover_img
                    .map(|hp| hp[0] >= r[0] && hp[0] <= r[2] && hp[1] >= r[1] && hp[1] <= r[3])
                    .unwrap_or(false);
                if is_hovered {
                    hovered_original = Some(line.text.clone());
                }

                let bg = Color32::from_rgba_unmultiplied(
                    line.bg_color[0],
                    line.bg_color[1],
                    line.bg_color[2],
                    245,
                );
                painter.rect_filled(srect, 3.0, bg);
                let border_stroke = if is_hovered {
                    Stroke::new(1.5_f32, Color32::from_rgb(66, 133, 244))
                } else {
                    Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(128, 128, 128, 70))
                };
                painter.rect_stroke(srect, 3.0, border_stroke, StrokeKind::Outside);

                // Auto-fit font size inside the line bounding box
                let box_h = srect.height().max(10.0);
                let box_w = (srect.width() - 4.0).max(20.0);
                let mut font_size = (box_h * 0.78).clamp(9.0, 36.0 * scale.max(0.5));
                let fg = c32(contrast_text_color(line.bg_color));

                let mut galley =
                    painter.layout_no_wrap(translated.clone(), FontId::proportional(font_size), fg);
                if galley.size().x > box_w {
                    let shrink = (box_w / galley.size().x).clamp(0.45, 1.0);
                    font_size = (font_size * shrink).max(8.5);
                    galley = painter.layout_no_wrap(
                        translated.clone(),
                        FontId::proportional(font_size),
                        fg,
                    );
                }
                let text_pos = pos2(
                    srect.min.x + 2.0,
                    srect.center().y - galley.size().y * 0.5,
                );
                painter.galley(text_pos, galley, fg);
            }
            return hovered_original;
        }
    }

    // Mode B: Google Lens interactive word selection highlights
    for (li, line) in ocr.lines.iter().enumerate() {
        let sel_line = lens.selected_words.get(li);
        for (wi, word) in line.words.iter().enumerate() {
            let wr = word.rect;
            let srect = Rect::from_min_max(to_screen([wr[0], wr[1]]), to_screen([wr[2], wr[3]]))
                .expand(1.0);
            let selected = sel_line.and_then(|v| v.get(wi)).copied().unwrap_or(false);
            let hovered = hover_img
                .map(|hp| hp[0] >= wr[0] && hp[0] <= wr[2] && hp[1] >= wr[1] && hp[1] <= wr[3])
                .unwrap_or(false);

            let (fill, stroke) = if selected {
                (
                    Color32::from_rgba_unmultiplied(66, 133, 244, 115),
                    Stroke::new(1.2_f32, Color32::from_rgb(26, 115, 232)),
                )
            } else if hovered {
                (
                    Color32::from_rgba_unmultiplied(255, 255, 255, 110),
                    Stroke::new(1.2_f32, Color32::from_rgb(66, 133, 244)),
                )
            } else {
                (
                    Color32::from_rgba_unmultiplied(255, 255, 255, 65),
                    Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(66, 133, 244, 120)),
                )
            };
            painter.rect_filled(srect, 2.0, fill);
            painter.rect_stroke(srect, 2.0, stroke, StrokeKind::Inside);
        }
    }

    if let Some((a, b)) = lens.drag_box {
        let (min, max) = normalize_rect(a, b);
        let drect = Rect::from_min_max(to_screen(min), to_screen(max));
        painter.rect_filled(drect, 2.0, Color32::from_rgba_unmultiplied(66, 133, 244, 40));
        painter.rect_stroke(
            drect,
            2.0,
            Stroke::new(1.5_f32, Color32::from_rgb(26, 115, 232)),
            StrokeKind::Inside,
        );
    }

    None
}

// ----------------- Canvas Annotation Live Painter -----------------

fn c32(c: [u8; 4]) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])
}

fn oval_points(rect: Rect, steps: usize) -> Vec<Pos2> {
    let c = rect.center();
    let rx = rect.width() * 0.5;
    let ry = rect.height() * 0.5;
    (0..steps)
        .map(|i| {
            let a = (i as f32 / steps as f32) * TAU;
            pos2(c.x + a.cos() * rx, c.y + a.sin() * ry)
        })
        .collect()
}

fn paint_annotation(
    painter: &egui::Painter,
    ann: &Annotation,
    base_image: Option<&RgbaImage>,
    to_screen: &impl Fn([f32; 2]) -> Pos2,
    scale: f32,
) {
    match ann {
        Annotation::Rect { min, max, color, stroke, filled } => {
            let rect = Rect::from_min_max(to_screen(*min), to_screen(*max));
            if *filled {
                painter.rect_filled(
                    rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(color[0], color[1], color[2], 70),
                );
            }
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new((*stroke * scale).max(1.5), c32(*color)),
                StrokeKind::Middle,
            );
        }
        Annotation::Oval { min, max, color, stroke, filled } => {
            let rect = Rect::from_min_max(to_screen(*min), to_screen(*max));
            let pts = oval_points(rect, 48);
            let fill_col = if *filled {
                Color32::from_rgba_unmultiplied(color[0], color[1], color[2], 70)
            } else {
                Color32::TRANSPARENT
            };
            painter.add(Shape::convex_polygon(
                pts,
                fill_col,
                Stroke::new((*stroke * scale).max(1.5), c32(*color)),
            ));
        }
        Annotation::Line { start, end, color, stroke } => {
            painter.line_segment(
                [to_screen(*start), to_screen(*end)],
                Stroke::new((*stroke * scale).max(1.5), c32(*color)),
            );
        }
        Annotation::Arrow { start, end, color, stroke } => {
            let a = to_screen(*start);
            let b = to_screen(*end);
            let d = b - a;
            let len = d.length();
            if len < 2.0 {
                return;
            }
            let dir = d / len;
            let sw = (*stroke * scale).max(1.5);
            let head_len = (sw * 4.2).max(10.0).min(len * 0.6);
            let head_half = head_len * 0.45;
            let shaft_end = b - dir * (head_len * 0.72);
            let col = c32(*color);

            painter.line_segment([a, shaft_end], Stroke::new(sw, col));

            let base = b - dir * head_len;
            let perp = vec2(-dir.y, dir.x);
            let tri = vec![b, base + perp * head_half, base - perp * head_half];
            painter.add(Shape::convex_polygon(tri, col, Stroke::NONE));
        }
        Annotation::Pen { points, color, stroke } => {
            if points.len() < 2 {
                return;
            }
            let pts: Vec<Pos2> = points.iter().map(|p| to_screen(*p)).collect();
            painter.add(Shape::line(pts, Stroke::new((*stroke * scale).max(1.5), c32(*color))));
        }
        Annotation::Text { pos, text, color, font_size, bg_pill } => {
            if text.is_empty() {
                return;
            }
            let sp = to_screen(*pos);
            let fs = (*font_size * scale).max(8.0);
            let galley = painter.layout_no_wrap(text.clone(), FontId::proportional(fs), c32(*color));
            if *bg_pill {
                let pad_x = fs * 0.35;
                let pad_y = fs * 0.22;
                let bg = if contrast_text_color(*color)[0] < 128 {
                    Color32::from_rgba_unmultiplied(17, 24, 39, 215)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 235)
                };
                let bg_rect = Rect::from_min_size(
                    sp - vec2(pad_x, pad_y),
                    galley.size() + vec2(pad_x * 2.0, pad_y * 2.0),
                );
                painter.rect_filled(bg_rect, CornerRadius::same((fs * 0.25).clamp(4.0, 10.0) as u8), bg);
            }
            painter.galley(sp, galley, c32(*color));
        }
        Annotation::Number { pos, value, color, radius } => {
            let c = to_screen(*pos);
            let r = (*radius * scale).max(8.0);
            painter.circle_filled(
                c + vec2(1.5 * scale, 2.0 * scale),
                r + 1.0,
                Color32::from_rgba_unmultiplied(0, 0, 0, 90),
            );
            painter.circle_filled(c, r, c32(*color));
            painter.circle_stroke(
                c,
                r,
                Stroke::new((r * 0.13).max(1.5), Color32::from_rgba_unmultiplied(255, 255, 255, 235)),
            );
            let label = value.to_string();
            let fs = if label.len() <= 1 {
                r * 1.35
            } else if label.len() == 2 {
                r * 1.1
            } else {
                r * 0.88
            };
            painter.text(
                c,
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(fs),
                c32(contrast_text_color(*color)),
            );
        }
        Annotation::Blur { min, max, block_size } => {
            let Some(img) = base_image else {
                let rect = Rect::from_min_max(to_screen(*min), to_screen(*max));
                painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(120, 120, 120, 220));
                return;
            };
            let (iw, ih) = img.dimensions();
            let x0 = min[0].min(max[0]).floor().clamp(0.0, iw as f32) as u32;
            let y0 = min[1].min(max[1]).floor().clamp(0.0, ih as f32) as u32;
            let x1 = min[0].max(max[0]).ceil().clamp(0.0, iw as f32) as u32;
            let y1 = min[1].max(max[1]).ceil().clamp(0.0, ih as f32) as u32;
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            // Cap live preview quads to ~2500 tiles so even full-screen blurs stay 60+ FPS
            let area = (x1 - x0) as f32 * (y1 - y0) as f32;
            let min_step = (area / 2500.0).sqrt().ceil() as u32;
            let step = (*block_size).clamp(4, 40).max(min_step).max(1);

            let mut by = y0;
            while by < y1 {
                let by_end = (by + step).min(y1);
                let sy = ((by + by_end) / 2).min(ih - 1);
                let mut bx = x0;
                while bx < x1 {
                    let bx_end = (bx + step).min(x1);
                    let sx = ((bx + bx_end) / 2).min(iw - 1);
                    let px = img.get_pixel(sx, sy);
                    let tile = Rect::from_min_max(
                        to_screen([bx as f32, by as f32]),
                        to_screen([bx_end as f32, by_end as f32]),
                    );
                    painter.rect_filled(tile, 0.0, Color32::from_rgb(px[0], px[1], px[2]));
                    bx = bx_end;
                }
                by = by_end;
            }
        }
    }
}
