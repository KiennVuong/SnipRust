#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod hotkey;
mod model;
mod render;

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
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
use crate::model::{
    Annotation, Document, PALETTE, ShapeKind, Tool, contrast_text_color, normalize_rect,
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
    MoveSelected { idx: usize, last_pos: [f32; 2], snapshot_taken: bool },
}

struct SnipApp {
    mode: Mode,
    pending_capture: bool,
    start_hidden: bool,
    hwnd: Option<isize>,
    trigger_event: Option<isize>,
    hotkey_rx: Option<Receiver<Result<ScreenCapture, String>>>,
    fonts: FontBundle,
    base_image: Option<RgbaImage>,
    base_texture: Option<TextureHandle>,
    doc: Document,

    tool: Tool,
    last_shape: ShapeKind,
    show_subbar: bool,

    color: [u8; 4],
    highlighter_color: [u8; 4],
    stroke_size: f32,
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
}

impl SnipApp {
    fn new(fonts: FontBundle, trigger_event: Option<isize>) -> Self {
        Self {
            mode: Mode::Editor,
            pending_capture: false,
            start_hidden: false,
            hwnd: None,
            trigger_event,
            hotkey_rx: None,
            fonts,
            base_image: None,
            base_texture: None,
            doc: Document::default(),
            tool: Tool::Shape(ShapeKind::Rect),
            last_shape: ShapeKind::Rect,
            show_subbar: true,
            color: PALETTE[0].1,             // Green #22C55E (matches SketchUp screenshot)
            highlighter_color: PALETTE[2].1, // Yellow
            stroke_size: 4.0,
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
    }

    fn do_capture_now(&mut self, ctx: &egui::Context, hwnd: Option<isize>) {
        self.commit_active_text();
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
        let data = ImageData {
            width: rendered.width() as usize,
            height: rendered.height() as usize,
            bytes: rendered.into_raw().into(),
        };
        match Clipboard::new().and_then(|mut cb| cb.set_image(data)) {
            Ok(()) => {
                self.clear_workspace();
                self.set_status("Đã copy vào Clipboard!", false);
                hotkey::hide_to_background(self.hwnd);
            }
            Err(e) => self.set_status(format!("Lỗi copy Clipboard: {e}"), true),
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
        if let Tool::Shape(sk) = tool {
            self.last_shape = sk;
        }
        self.tool = tool;
        self.show_subbar = true;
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
            )
        });

        let (cmd_n, cmd_c, cmd_v, cmd_s, cmd_z, cmd_y, del, esc, kv, kp, kh, kr, ko, kl, ka, kt, kn) = keys;

        if cmd_n {
            self.pending_capture = true;
            return;
        }
        if cmd_s {
            self.save_png();
        }
        if cmd_c {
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
            } else {
                self.discard_and_hide();
                return;
            }
        }

        if kv {
            self.select_tool(Tool::Select);
        } else if kp {
            self.select_tool(Tool::Pen);
        } else if kh {
            self.select_tool(Tool::Highlighter);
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

                    // Left: [+ New] + [Paste]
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

                                    if matches!(active_shape, ShapeKind::Rect | ShapeKind::Oval) {
                                        toolbar_divider(ui);
                                        ui.checkbox(&mut self.shape_filled, "Fill");
                                    }

                                    toolbar_divider(ui);
                                    ui_color_swatches(ui, &mut self.color);
                                    toolbar_divider(ui);
                                    ui.label(RichText::new("Nét").small().color(Color32::from_rgb(75, 85, 99)));
                                    ui.add(
                                        egui::Slider::new(&mut self.stroke_size, 2.0..=12.0)
                                            .show_value(false)
                                            .step_by(1.0),
                                    );
                                    ui.label(RichText::new(format!("{:.0}", self.stroke_size)).small());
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
                            }
                        });
                    });
            });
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
                                "{} x {} px  |  Ctrl+C: Copy & ẩn  |  Esc: Bỏ  |  PrtScr: Chụp mới  |  Zoom {:.0}%",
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
                            img_rect,
                            ui.id().with("snip_canvas"),
                            Sense::click_and_drag(),
                        );

                        if resp.hovered() {
                            let icon = match self.tool {
                                Tool::Select => CursorIcon::Default,
                                Tool::Text => CursorIcon::Text,
                                _ => CursorIcon::Crosshair,
                            };
                            ctx.set_cursor_icon(icon);
                        }

                        let to_screen = |p: [f32; 2]| -> Pos2 {
                            pos2(img_rect.min.x + p[0] * scale, img_rect.min.y + p[1] * scale)
                        };
                        let to_image = |p: Pos2| -> [f32; 2] {
                            [
                                ((p.x - img_rect.min.x) / scale).clamp(0.0, img_size.x),
                                ((p.y - img_rect.min.y) / scale).clamp(0.0, img_size.y),
                            ]
                        };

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
                            paint_annotation(&painter, ann, &to_screen, scale);

                            if self.selected_idx == Some(idx) {
                                let (bmin, bmax) = ann.bounds();
                                let srect =
                                    Rect::from_min_max(to_screen(bmin), to_screen(bmax)).expand(4.0);
                                painter.rect_stroke(
                                    srect,
                                    3.0,
                                    Stroke::new(1.5_f32, Color32::from_rgb(0, 103, 192)),
                                    StrokeKind::Outside,
                                );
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
                                    paint_annotation(&painter, &preview, &to_screen, scale);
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
                                    paint_annotation(&painter, &preview, &to_screen, scale);
                                }
                                DragAction::NewLine { start, current } => {
                                    let preview = Annotation::Line {
                                        start: *start,
                                        end: *current,
                                        color: self.color,
                                        stroke: self.stroke_size,
                                    };
                                    paint_annotation(&painter, &preview, &to_screen, scale);
                                }
                                DragAction::NewArrow { start, current } => {
                                    let preview = Annotation::Arrow {
                                        start: *start,
                                        end: *current,
                                        color: self.color,
                                        stroke: self.stroke_size,
                                    };
                                    paint_annotation(&painter, &preview, &to_screen, scale);
                                }
                                DragAction::NewPen { points, color, stroke } => {
                                    let preview = Annotation::Pen {
                                        points: points.clone(),
                                        color: *color,
                                        stroke: *stroke,
                                    };
                                    paint_annotation(&painter, &preview, &to_screen, scale);
                                }
                                DragAction::MoveSelected { .. } => {}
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

        // Double-click existing text to edit
        if resp.double_clicked() {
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

        // Single click tools: Number stamp, Text placement, Select
        if resp.clicked() && self.active_text.is_none() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);
                match self.tool {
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
                    _ => {}
                }
            }
        }

        // Drag start
        if resp.drag_started() && self.active_text.is_none() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);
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
                    Tool::Number | Tool::Text => {}
                }
            }
        }

        // Dragging
        if resp.dragged() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let p = to_image(pos);
                if let Some(drag) = &mut self.drag {
                    match drag {
                        DragAction::NewRect { current, .. }
                        | DragAction::NewOval { current, .. }
                        | DragAction::NewLine { current, .. }
                        | DragAction::NewArrow { current, .. } => {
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
                    }
                }
            }
        }

        // Drag end -> commit shape
        if resp.drag_stopped() {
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
                    DragAction::MoveSelected { .. } => {}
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
            self.exit_overlay_to_editor(ctx);
            self.load_image(ctx, cropped);
            self.set_status(format!("Đã chụp {w}x{h} px — Ctrl+C để copy vào Clipboard, Esc để bỏ"), false);
        }
    }
}

impl eframe::App for SnipApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.hwnd.is_none() {
            if let Some(h) = extract_hwnd(frame) {
                self.hwnd = Some(h);
                let (tx, rx) = mpsc::channel();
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

        match self.mode {
            Mode::Overlay(_) => {
                self.ui_overlay(ctx);
            }
            Mode::Editor => {
                self.handle_shortcuts(ctx);
                self.ui_toolbar(ctx);
                self.ui_statusbar(ctx);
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
    }
}
