use image::metadata::Orientation;

pub const MIN_ZOOM: f32 = 0.01;
pub const MAX_ZOOM: f32 = 64.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub window: (f32, f32),
    pub top: f32,
    pub bottom: f32,
}

impl Area {
    pub fn size(&self) -> (f32, f32) {
        (
            self.window.0.max(1.0),
            (self.window.1 - self.top - self.bottom).max(1.0),
        )
    }

    pub fn center(&self) -> (f32, f32) {
        let (width, height) = self.size();
        (width / 2.0, self.top + height / 2.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn([[i8; 2]; 2]);

impl Default for Turn {
    fn default() -> Self {
        Self([[1, 0], [0, 1]])
    }
}

impl Turn {
    pub const RIGHT: Self = Self([[0, -1], [1, 0]]);
    pub const LEFT: Self = Self([[0, 1], [-1, 0]]);
    pub const FLIP_HORIZONTAL: Self = Self([[-1, 0], [0, 1]]);
    pub const FLIP_VERTICAL: Self = Self([[1, 0], [0, -1]]);

    pub fn then(self, next: Self) -> Self {
        let (a, b) = (next.0, self.0);
        let cell = |r: usize, c: usize| a[r][0] * b[0][c] + a[r][1] * b[1][c];
        Self([[cell(0, 0), cell(0, 1)], [cell(1, 0), cell(1, 1)]])
    }

    pub fn apply(self, (x, y): (f32, f32)) -> (f32, f32) {
        let m = self.0.map(|row| row.map(f32::from));
        (m[0][0] * x + m[0][1] * y, m[1][0] * x + m[1][1] * y)
    }

    pub fn undo(self, (x, y): (f32, f32)) -> (f32, f32) {
        let m = self.0.map(|row| row.map(f32::from));
        (m[0][0] * x + m[1][0] * y, m[0][1] * x + m[1][1] * y)
    }

    pub fn size(self, (width, height): (f32, f32)) -> (f32, f32) {
        if self.0[0][0] == 0 {
            (height, width)
        } else {
            (width, height)
        }
    }

    pub fn orientation(self) -> Orientation {
        match self.0 {
            [[1, 0], [0, 1]] => Orientation::NoTransforms,
            [[0, -1], [1, 0]] => Orientation::Rotate90,
            [[-1, 0], [0, -1]] => Orientation::Rotate180,
            [[0, 1], [-1, 0]] => Orientation::Rotate270,
            [[-1, 0], [0, 1]] => Orientation::FlipHorizontal,
            [[1, 0], [0, -1]] => Orientation::FlipVertical,
            [[0, 1], [1, 0]] => Orientation::Rotate90FlipH,
            _ => Orientation::Rotate270FlipH,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub matrix: [[f32; 2]; 2],
    pub offset: [f32; 2],
    pub visible: [f32; 4],
    pub zoom: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: f32,
    pub offset: (f32, f32),
    pub fit: bool,
    pub turn: Turn,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            offset: (0.0, 0.0),
            fit: true,
            turn: Turn::default(),
        }
    }
}

impl View {
    pub fn effective_zoom(&self, area: &Area, image: (f32, f32)) -> f32 {
        if !self.fit {
            return self.zoom;
        }
        let (width, height) = self.turn.size(image);
        let (area_width, area_height) = area.size();
        (area_width / width).min(area_height / height).min(1.0)
    }

    fn unfit(&mut self, area: &Area, image: (f32, f32)) {
        if self.fit {
            self.zoom = self.effective_zoom(area, image);
            self.offset = (0.0, 0.0);
            self.fit = false;
        }
    }

    pub fn set_fit(&mut self) {
        self.fit = true;
        self.offset = (0.0, 0.0);
    }

    pub fn set_actual_size(&mut self) {
        self.fit = false;
        self.zoom = 1.0;
        self.offset = (0.0, 0.0);
    }

    pub fn zoom_at(&mut self, factor: f32, anchor: (f32, f32), area: &Area, image: (f32, f32)) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.unfit(area, image);
        let center = area.center();
        let old = self.zoom;
        let lowest = MIN_ZOOM.min(old);
        self.zoom = (old * factor).clamp(lowest, MAX_ZOOM);
        let ratio = self.zoom / old;
        let axis = |anchor: f32, offset: f32| anchor - (anchor - offset) * ratio;
        self.offset = (
            axis(anchor.0 - center.0, self.offset.0),
            axis(anchor.1 - center.1, self.offset.1),
        );
        self.keep_visible(area, image);
    }

    pub fn pan(&mut self, delta: (f32, f32), area: &Area, image: (f32, f32)) {
        self.unfit(area, image);
        self.offset.0 += delta.0;
        self.offset.1 += delta.1;
        self.keep_visible(area, image);
    }

    pub fn keep_visible(&mut self, area: &Area, image: (f32, f32)) {
        if self.fit {
            return;
        }
        let (width, height) = self.turn.size(image);
        let (area_width, area_height) = area.size();
        let clamp = |offset: f32, extent: f32, available: f32| {
            let slack = (extent * self.zoom - available).abs() / 2.0;
            offset.clamp(-slack, slack)
        };
        self.offset = (
            clamp(self.offset.0, width, area_width),
            clamp(self.offset.1, height, area_height),
        );
    }

    pub fn turn(&mut self, turn: Turn) {
        self.turn = self.turn.then(turn);
        self.offset = turn.apply(self.offset);
    }

    pub fn placement(&self, area: &Area, image: (f32, f32)) -> Placement {
        let zoom = self.effective_zoom(area, image);
        let offset = if self.fit { (0.0, 0.0) } else { self.offset };
        let (width, height) = self.turn.size(image);
        let center = area.center();
        let snap = |center: f32, extent: f32| {
            let edge = center - extent * zoom / 2.0;
            center + edge.round() - edge
        };
        let x = snap(center.0 + offset.0, width);
        let y = snap(center.1 + offset.1, height);
        let (window_width, window_height) = area.window;
        let column = |unit: (f32, f32), extent: f32| {
            let (dx, dy) = self.turn.apply(unit);
            [
                dx * extent * zoom * 2.0 / window_width,
                -dy * extent * zoom * 2.0 / window_height,
            ]
        };
        let corner = |sx: f32, sy: f32| {
            let (dx, dy) = self.turn.undo((sx - x, sy - y));
            (dx / (image.0 * zoom) + 0.5, dy / (image.1 * zoom) + 0.5)
        };
        let (area_width, area_height) = area.size();
        let (ax, ay) = corner(0.0, area.top);
        let (bx, by) = corner(area_width, area.top + area_height);
        Placement {
            matrix: [column((1.0, 0.0), image.0), column((0.0, 1.0), image.1)],
            offset: [2.0 * x / window_width - 1.0, 1.0 - 2.0 * y / window_height],
            visible: [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)].map(|v| v.clamp(0.0, 1.0)),
            zoom,
        }
    }
}

#[cfg(test)]
mod tests;
