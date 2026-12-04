#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShapeKind {
    Rect,
    Oval,
    Line,
    Arrow,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Pen,
    Highlighter,
    Eraser,
    Blur,
    Shape(ShapeKind),
    Text,
    Number,
    Crop,
    Lens,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    LineStart,
    LineEnd,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Annotation {
    Rect {
        min: [f32; 2],
        max: [f32; 2],
        color: [u8; 4],
        stroke: f32,
        filled: bool,
    },
    Oval {
        min: [f32; 2],
        max: [f32; 2],
        color: [u8; 4],
        stroke: f32,
        filled: bool,
    },
    Line {
        start: [f32; 2],
        end: [f32; 2],
        color: [u8; 4],
        stroke: f32,
    },
    Arrow {
        start: [f32; 2],
        end: [f32; 2],
        color: [u8; 4],
        stroke: f32,
    },
    Pen {
        points: Vec<[f32; 2]>,
        color: [u8; 4],
        stroke: f32,
    },
    Text {
        pos: [f32; 2],
        text: String,
        color: [u8; 4],
        font_size: f32,
        bg_pill: bool,
    },
    Number {
        pos: [f32; 2],
        value: u32,
        color: [u8; 4],
        radius: f32,
    },
    Blur {
        min: [f32; 2],
        max: [f32; 2],
        block_size: u32,
    },
}

pub const PALETTE: &[(&str, [u8; 4])] = &[
    ("Xanh lá", [34, 197, 94, 255]),
    ("Đỏ", [239, 68, 68, 255]),
    ("Vàng", [250, 204, 21, 255]),
    ("Xanh dương", [37, 99, 235, 255]),
    ("Cam", [249, 115, 22, 255]),
    ("Tím", [168, 85, 247, 255]),
    ("Trắng", [255, 255, 255, 255]),
    ("Đen", [17, 24, 39, 255]),
];

pub fn normalize_rect(a: [f32; 2], b: [f32; 2]) -> ([f32; 2], [f32; 2]) {
    ([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])])
}

pub fn rect_handles(min: [f32; 2], max: [f32; 2]) -> [(ResizeHandle, [f32; 2]); 8] {
    let mx = (min[0] + max[0]) * 0.5;
    let my = (min[1] + max[1]) * 0.5;
    [
        (ResizeHandle::TopLeft, [min[0], min[1]]),
        (ResizeHandle::Top, [mx, min[1]]),
        (ResizeHandle::TopRight, [max[0], min[1]]),
        (ResizeHandle::Right, [max[0], my]),
        (ResizeHandle::BottomRight, [max[0], max[1]]),
        (ResizeHandle::Bottom, [mx, max[1]]),
        (ResizeHandle::BottomLeft, [min[0], max[1]]),
        (ResizeHandle::Left, [min[0], my]),
    ]
}

pub fn hit_test_rect_handle(min: [f32; 2], max: [f32; 2], p: [f32; 2], tol: f32) -> Option<ResizeHandle> {
    for (h, pos) in rect_handles(min, max) {
        if (p[0] - pos[0]).hypot(p[1] - pos[1]) <= tol {
            return Some(h);
        }
    }
    None
}

pub fn resize_rect_from_handle(
    orig_min: [f32; 2],
    orig_max: [f32; 2],
    handle: ResizeHandle,
    p: [f32; 2],
    min_size: f32,
) -> ([f32; 2], [f32; 2]) {
    let mut x0 = orig_min[0];
    let mut y0 = orig_min[1];
    let mut x1 = orig_max[0];
    let mut y1 = orig_max[1];

    match handle {
        ResizeHandle::TopLeft => {
            x0 = p[0];
            y0 = p[1];
        }
        ResizeHandle::Top => {
            y0 = p[1];
        }
        ResizeHandle::TopRight => {
            x1 = p[0];
            y0 = p[1];
        }
        ResizeHandle::Right => {
            x1 = p[0];
        }
        ResizeHandle::BottomRight => {
            x1 = p[0];
            y1 = p[1];
        }
        ResizeHandle::Bottom => {
            y1 = p[1];
        }
        ResizeHandle::BottomLeft => {
            x0 = p[0];
            y1 = p[1];
        }
        ResizeHandle::Left => {
            x0 = p[0];
        }
        ResizeHandle::LineStart | ResizeHandle::LineEnd => {}
    }

    let (nmin, mut nmax) = normalize_rect([x0, y0], [x1, y1]);
    if nmax[0] - nmin[0] < min_size {
        nmax[0] = nmin[0] + min_size;
    }
    if nmax[1] - nmin[1] < min_size {
        nmax[1] = nmin[1] + min_size;
    }
    (nmin, nmax)
}

pub fn contrast_text_color(bg: [u8; 4]) -> [u8; 4] {
    let luma = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
    if luma > 175.0 {
        [17, 24, 39, 255]
    } else {
        [255, 255, 255, 255]
    }
}

fn dist_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len_sq = ab[0] * ab[0] + ab[1] * ab[1];
    if len_sq < 1e-4 {
        return ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt();
    }
    let t = (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / len_sq).clamp(0.0, 1.0);
    let proj = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    ((p[0] - proj[0]).powi(2) + (p[1] - proj[1]).powi(2)).sqrt()
}

impl Annotation {
    pub fn translate(&mut self, dx: f32, dy: f32) {
        match self {
            Annotation::Rect { min, max, .. }
            | Annotation::Oval { min, max, .. }
            | Annotation::Blur { min, max, .. } => {
                min[0] += dx;
                min[1] += dy;
                max[0] += dx;
                max[1] += dy;
            }
            Annotation::Line { start, end, .. } | Annotation::Arrow { start, end, .. } => {
                start[0] += dx;
                start[1] += dy;
                end[0] += dx;
                end[1] += dy;
            }
            Annotation::Pen { points, .. } => {
                for pt in points {
                    pt[0] += dx;
                    pt[1] += dy;
                }
            }
            Annotation::Text { pos, .. } | Annotation::Number { pos, .. } => {
                pos[0] += dx;
                pos[1] += dy;
            }
        }
    }

    /// Return interactive resize/endpoint handle positions in image pixel coordinates.
    pub fn handles(&self) -> Vec<(ResizeHandle, [f32; 2])> {
        match self {
            Annotation::Rect { min, max, .. }
            | Annotation::Oval { min, max, .. }
            | Annotation::Blur { min, max, .. } => rect_handles(*min, *max).to_vec(),
            Annotation::Line { start, end, .. } | Annotation::Arrow { start, end, .. } => {
                vec![
                    (ResizeHandle::LineStart, *start),
                    (ResizeHandle::LineEnd, *end),
                ]
            }
            Annotation::Pen { .. } | Annotation::Text { .. } | Annotation::Number { .. } => {
                Vec::new()
            }
        }
    }

    pub fn hit_test_handle(&self, p: [f32; 2], tol: f32) -> Option<ResizeHandle> {
        for (h, pos) in self.handles() {
            if (p[0] - pos[0]).hypot(p[1] - pos[1]) <= tol {
                return Some(h);
            }
        }
        None
    }

    /// Resize a shape cleanly from its drag-start bounds `(orig_a, orig_b)` using `handle` and pointer `p`.
    pub fn apply_handle_drag(
        &mut self,
        handle: ResizeHandle,
        orig_a: [f32; 2],
        orig_b: [f32; 2],
        p: [f32; 2],
    ) {
        match self {
            Annotation::Rect { min, max, .. }
            | Annotation::Oval { min, max, .. }
            | Annotation::Blur { min, max, .. } => {
                let (nmin, nmax) = resize_rect_from_handle(orig_a, orig_b, handle, p, 4.0);
                *min = nmin;
                *max = nmax;
            }
            Annotation::Line { start, end, .. } | Annotation::Arrow { start, end, .. } => {
                match handle {
                    ResizeHandle::LineStart => *start = p,
                    ResizeHandle::LineEnd => *end = p,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Return anchor points `(a, b)` before starting a handle resize drag.
    pub fn resize_anchors(&self) -> ([f32; 2], [f32; 2]) {
        match self {
            Annotation::Rect { min, max, .. }
            | Annotation::Oval { min, max, .. }
            | Annotation::Blur { min, max, .. } => (*min, *max),
            Annotation::Line { start, end, .. } | Annotation::Arrow { start, end, .. } => {
                (*start, *end)
            }
            _ => self.bounds(),
        }
    }

    pub fn set_color(&mut self, new_color: [u8; 4]) -> bool {
        match self {
            Annotation::Rect { color, .. }
            | Annotation::Oval { color, .. }
            | Annotation::Line { color, .. }
            | Annotation::Arrow { color, .. }
            | Annotation::Text { color, .. }
            | Annotation::Number { color, .. } => {
                if *color != new_color {
                    *color = new_color;
                    return true;
                }
                false
            }
            Annotation::Pen { color, .. } => {
                let alpha = color[3];
                let c = [new_color[0], new_color[1], new_color[2], alpha];
                if *color != c {
                    *color = c;
                    return true;
                }
                false
            }
            Annotation::Blur { .. } => false,
        }
    }

    pub fn set_blur_block_size(&mut self, new_size: u32) -> bool {
        if let Annotation::Blur { block_size, .. } = self {
            let clamped = new_size.clamp(4, 40);
            if *block_size != clamped {
                *block_size = clamped;
                return true;
            }
        }
        false
    }

    pub fn set_stroke(&mut self, new_stroke: f32) -> bool {
        match self {
            Annotation::Rect { stroke, .. }
            | Annotation::Oval { stroke, .. }
            | Annotation::Line { stroke, .. }
            | Annotation::Arrow { stroke, .. } => {
                if (*stroke - new_stroke).abs() > 0.01 {
                    *stroke = new_stroke;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn set_filled(&mut self, new_filled: bool) -> bool {
        match self {
            Annotation::Rect { filled, .. } | Annotation::Oval { filled, .. } => {
                if *filled != new_filled {
                    *filled = new_filled;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn bounds(&self) -> ([f32; 2], [f32; 2]) {
        match self {
            Annotation::Rect { min, max, .. }
            | Annotation::Oval { min, max, .. }
            | Annotation::Blur { min, max, .. } => (*min, *max),
            Annotation::Line { start, end, .. } | Annotation::Arrow { start, end, .. } => {
                normalize_rect(*start, *end)
            }
            Annotation::Pen { points, .. } => {
                let mut min = [f32::INFINITY, f32::INFINITY];
                let mut max = [f32::NEG_INFINITY, f32::NEG_INFINITY];
                for p in points {
                    min[0] = min[0].min(p[0]);
                    min[1] = min[1].min(p[1]);
                    max[0] = max[0].max(p[0]);
                    max[1] = max[1].max(p[1]);
                }
                if !min[0].is_finite() {
                    ([0.0, 0.0], [0.0, 0.0])
                } else {
                    (min, max)
                }
            }
            Annotation::Text { pos, text, font_size, .. } => {
                let lines: Vec<&str> = text.lines().collect();
                let line_count = lines.len().max(1) as f32;
                let max_chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1).max(1) as f32;
                let w = (max_chars * font_size * 0.56).max(*font_size * 1.5);
                let h = line_count * font_size * 1.25;
                let pad_x = font_size * 0.35;
                let pad_y = font_size * 0.22;
                ([pos[0] - pad_x, pos[1] - pad_y], [pos[0] + w + pad_x, pos[1] + h + pad_y])
            }
            Annotation::Number { pos, radius, .. } => (
                [pos[0] - radius, pos[1] - radius],
                [pos[0] + radius, pos[1] + radius],
            ),
        }
    }

    pub fn hit_test(&self, p: [f32; 2], tol: f32) -> bool {
        match self {
            Annotation::Rect { min, max, stroke, filled, .. } => {
                let pad = tol.max(*stroke * 0.8);
                let inside_outer = p[0] >= min[0] - pad
                    && p[0] <= max[0] + pad
                    && p[1] >= min[1] - pad
                    && p[1] <= max[1] + pad;
                if !inside_outer {
                    return false;
                }
                if *filled {
                    return true;
                }
                let inside_inner = p[0] > min[0] + pad
                    && p[0] < max[0] - pad
                    && p[1] > min[1] + pad
                    && p[1] < max[1] - pad;
                !inside_inner
            }
            Annotation::Oval { min, max, stroke, filled, .. } => {
                let cx = (min[0] + max[0]) * 0.5;
                let cy = (min[1] + max[1]) * 0.5;
                let rx = ((max[0] - min[0]) * 0.5).max(1.0);
                let ry = ((max[1] - min[1]) * 0.5).max(1.0);
                let pad = tol.max(*stroke * 0.9);
                let nx_out = (p[0] - cx) / (rx + pad);
                let ny_out = (p[1] - cy) / (ry + pad);
                if nx_out * nx_out + ny_out * ny_out > 1.0 {
                    return false;
                }
                if *filled || rx <= pad || ry <= pad {
                    return true;
                }
                let nx_in = (p[0] - cx) / (rx - pad);
                let ny_in = (p[1] - cy) / (ry - pad);
                nx_in * nx_in + ny_in * ny_in >= 1.0
            }
            Annotation::Line { start, end, stroke, .. }
            | Annotation::Arrow { start, end, stroke, .. } => {
                dist_to_segment(p, *start, *end) <= tol.max(*stroke * 1.5)
            }
            Annotation::Pen { points, stroke, .. } => {
                let thresh = tol.max(*stroke * 1.2);
                points.windows(2).any(|w| dist_to_segment(p, w[0], w[1]) <= thresh)
            }
            Annotation::Text { .. } => {
                let (min, max) = self.bounds();
                p[0] >= min[0] - tol && p[0] <= max[0] + tol && p[1] >= min[1] - tol && p[1] <= max[1] + tol
            }
            Annotation::Number { pos, radius, .. } => {
                let d = ((p[0] - pos[0]).powi(2) + (p[1] - pos[1]).powi(2)).sqrt();
                d <= radius + tol * 0.5
            }
            Annotation::Blur { min, max, .. } => {
                p[0] >= min[0] - tol && p[0] <= max[0] + tol && p[1] >= min[1] - tol && p[1] <= max[1] + tol
            }
        }
    }
}

#[derive(Clone)]
pub struct Document {
    pub annotations: Vec<Annotation>,
    pub next_number: u32,
    undo_stack: Vec<(Vec<Annotation>, u32)>,
    redo_stack: Vec<(Vec<Annotation>, u32)>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            annotations: Vec::new(),
            next_number: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }
}

impl Document {
    pub fn snapshot(&mut self) {
        self.undo_stack.push((self.annotations.clone(), self.next_number));
        if self.undo_stack.len() > 100 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn push(&mut self, ann: Annotation) {
        self.snapshot();
        self.annotations.push(ann);
    }

    pub fn add_number(&mut self, pos: [f32; 2], color: [u8; 4], radius: f32) -> usize {
        self.snapshot();
        let value = self.next_number;
        self.next_number = self.next_number.saturating_add(1);
        self.annotations.push(Annotation::Number { pos, value, color, radius });
        self.annotations.len() - 1
    }

    pub fn remove(&mut self, idx: usize) {
        if idx < self.annotations.len() {
            self.snapshot();
            self.annotations.remove(idx);
        }
    }

    pub fn clear(&mut self) {
        if !self.annotations.is_empty() || self.next_number != 1 {
            self.snapshot();
            self.annotations.clear();
            self.next_number = 1;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        if let Some((prev_anns, prev_num)) = self.undo_stack.pop() {
            self.redo_stack.push((
                std::mem::replace(&mut self.annotations, prev_anns),
                std::mem::replace(&mut self.next_number, prev_num),
            ));
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some((next_anns, next_num)) = self.redo_stack.pop() {
            self.undo_stack.push((
                std::mem::replace(&mut self.annotations, next_anns),
                std::mem::replace(&mut self.next_number, next_num),
            ));
            true
        } else {
            false
        }
    }

    pub fn hit_test_top(&self, p: [f32; 2], tol: f32) -> Option<usize> {
        self.annotations
            .iter()
            .enumerate()
            .rev()
            .find(|(_, a)| a.hit_test(p, tol))
            .map(|(i, _)| i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_numbering_and_undo_redo() {
        let mut doc = Document::default();
        assert_eq!(doc.next_number, 1);

        doc.add_number([50.0, 50.0], [239, 68, 68, 255], 16.0);
        doc.add_number([120.0, 80.0], [239, 68, 68, 255], 16.0);
        assert_eq!(doc.annotations.len(), 2);
        assert_eq!(doc.next_number, 3);

        assert!(doc.undo());
        assert_eq!(doc.annotations.len(), 1);
        assert_eq!(doc.next_number, 2);

        assert!(doc.redo());
        assert_eq!(doc.annotations.len(), 2);
        assert_eq!(doc.next_number, 3);
    }

    #[test]
    fn hit_test_and_translate() {
        let mut doc = Document::default();
        doc.add_number([100.0, 100.0], [34, 197, 94, 255], 18.0);
        assert_eq!(doc.hit_test_top([105.0, 105.0], 6.0), Some(0));
        assert_eq!(doc.hit_test_top([200.0, 200.0], 6.0), None);

        doc.annotations[0].translate(50.0, -20.0);
        assert_eq!(doc.hit_test_top([150.0, 80.0], 6.0), Some(0));
    }

    #[test]
    fn rect_and_arrow_resize_handles() {
        let mut rect = Annotation::Rect {
            min: [10.0, 20.0],
            max: [110.0, 120.0],
            color: [239, 68, 68, 255],
            stroke: 4.0,
            filled: false,
        };
        assert_eq!(rect.hit_test_handle([110.0, 120.0], 8.0), Some(ResizeHandle::BottomRight));
        assert_eq!(rect.hit_test_handle([60.0, 20.0], 8.0), Some(ResizeHandle::Top));

        let (a, b) = rect.resize_anchors();
        rect.apply_handle_drag(ResizeHandle::BottomRight, a, b, [200.0, 180.0]);
        assert_eq!(rect.bounds(), ([10.0, 20.0], [200.0, 180.0]));

        // Crossover drag (dragging TopLeft past BottomRight) still produces valid normalized rect
        let (a2, b2) = rect.resize_anchors();
        rect.apply_handle_drag(ResizeHandle::TopLeft, a2, b2, [260.0, 220.0]);
        assert_eq!(rect.bounds(), ([200.0, 180.0], [260.0, 220.0]));

        let mut arrow = Annotation::Arrow {
            start: [10.0, 10.0],
            end: [100.0, 50.0],
            color: [34, 197, 94, 255],
            stroke: 4.0,
        };
        assert_eq!(arrow.hit_test_handle([100.0, 50.0], 8.0), Some(ResizeHandle::LineEnd));
        let (sa, sb) = arrow.resize_anchors();
        arrow.apply_handle_drag(ResizeHandle::LineEnd, sa, sb, [160.0, 90.0]);
        assert_eq!(arrow.bounds(), ([10.0, 10.0], [160.0, 90.0]));
    }
}
