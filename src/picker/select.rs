//! Choosing a place on a frozen frame of the outputs: an area (an
//! interactive screenshot's region) or a point (`PickColor`, under the
//! loupe). Each output shows its own frozen frame; positions are kept in
//! the output's logical pixels and answered in its buffer's pixels.
//!
//! The pointer: a press starts an area, dragging stretches it, releasing
//! ends it (an area of a few pixels is a click and selects nothing). A
//! click picks a point.
//!
//! The keyboard alone works too: the arrows move a point (Shift: ten
//! times as far), Space starts an area at it and ends it, Enter confirms
//! (the area, or the point), Escape cancels.

/// An area in an output's logical pixels: x, y, width, height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn spanning(a: (f64, f64), b: (f64, f64)) -> Self {
        Self {
            x: a.0.min(b.0),
            y: a.1.min(b.1),
            w: (a.0 - b.0).abs(),
            h: (a.1 - b.1).abs(),
        }
    }
}

/// One output's frame: its logical size (the overlay's) and its buffer's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub logical: (f64, f64),
    pub buffer: (u32, u32),
}

impl Frame {
    /// A logical position in buffer pixels, inside the buffer.
    pub fn to_buffer(&self, (x, y): (f64, f64)) -> (u32, u32) {
        let sx = f64::from(self.buffer.0) / self.logical.0.max(1.0);
        let sy = f64::from(self.buffer.1) / self.logical.1.max(1.0);
        let bx = (x * sx)
            .floor()
            .clamp(0.0, f64::from(self.buffer.0.saturating_sub(1)));
        let by = (y * sy)
            .floor()
            .clamp(0.0, f64::from(self.buffer.1.saturating_sub(1)));
        (bx as u32, by as u32)
    }

    /// A logical area in buffer pixels: x, y, width, height (at least 1).
    pub fn rect_to_buffer(&self, r: Rect) -> (u32, u32, u32, u32) {
        let sx = f64::from(self.buffer.0) / self.logical.0.max(1.0);
        let sy = f64::from(self.buffer.1) / self.logical.1.max(1.0);
        let x0 = (r.x * sx).round().clamp(0.0, f64::from(self.buffer.0));
        let y0 = (r.y * sy).round().clamp(0.0, f64::from(self.buffer.1));
        let x1 = ((r.x + r.w) * sx)
            .round()
            .clamp(0.0, f64::from(self.buffer.0));
        let y1 = ((r.y + r.h) * sy)
            .round()
            .clamp(0.0, f64::from(self.buffer.1));
        let w = (x1 - x0).max(1.0).min(f64::from(self.buffer.0) - x0);
        let h = (y1 - y0).max(1.0).min(f64::from(self.buffer.1) - y0);
        (x0 as u32, y0 as u32, w as u32, h as u32)
    }

    fn clamp(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (
            x.clamp(0.0, (self.logical.0 - 1.0).max(0.0)),
            y.clamp(0.0, (self.logical.1 - 1.0).max(0.0)),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Area,
    Point,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Space,
    Enter,
    Escape,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Continue,
    Cancel,
    /// The output, and the area in its buffer's pixels.
    Area(usize, (u32, u32, u32, u32)),
    /// The output, and the point in its buffer's pixels.
    Point(usize, (u32, u32)),
}

/// An area smaller than this (logical pixels, either way) is a click.
const CLICK: f64 = 4.0;

#[derive(Debug, Clone)]
pub struct Select {
    mode: Mode,
    frames: Vec<Frame>,
    /// Where the pointer (or the keyboard's point) is: output, position.
    point: Option<(usize, (f64, f64))>,
    /// An area being made: output, the corner it started at.
    anchor: Option<(usize, (f64, f64))>,
    /// The button is held (a drag), as opposed to an area started with Space.
    dragging: bool,
    /// The area made last: output, area.
    area: Option<(usize, Rect)>,
}

/// What each output's overlay draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// The point on this output, if it is here.
    pub point: Option<(f64, f64)>,
    /// The area on this output (being made, or made).
    pub area: Option<Rect>,
    /// Whether an area is being made right now.
    pub making: bool,
}

impl Select {
    pub fn new(mode: Mode, frames: Vec<Frame>) -> Self {
        Self {
            mode,
            frames,
            point: None,
            anchor: None,
            dragging: false,
            area: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn point(&self) -> Option<(usize, (f64, f64))> {
        self.point
    }

    /// The point in its output's buffer pixels.
    pub fn point_in_buffer(&self) -> Option<(usize, (u32, u32))> {
        let (o, p) = self.point?;
        Some((o, self.frames.get(o)?.to_buffer(p)))
    }

    fn current(&self) -> Option<(usize, Rect)> {
        match (self.anchor, self.point) {
            (Some((ao, a)), Some((po, p))) if ao == po => Some((ao, Rect::spanning(a, p))),
            (Some((ao, a)), _) => Some((ao, Rect::spanning(a, a))),
            _ => self.area,
        }
    }

    pub fn view(&self, output: usize) -> View {
        let point = self.point.filter(|(o, _)| *o == output).map(|(_, p)| p);
        let area = self.current().filter(|(o, _)| *o == output).map(|(_, r)| r);
        View {
            point,
            area,
            making: self.anchor.is_some(),
        }
    }

    /// The pointer is over `output` at `at` (logical pixels).
    pub fn motion(&mut self, output: usize, at: (f64, f64)) {
        let Some(frame) = self.frames.get(output) else {
            return;
        };
        let at = frame.clamp(at);
        // An area stays on the output it started on.
        if let Some((ao, _)) = self.anchor
            && ao != output
        {
            return;
        }
        self.point = Some((output, at));
    }

    pub fn leave(&mut self, output: usize) {
        if self.point.is_some_and(|(o, _)| o == output) && self.anchor.is_none() {
            self.point = None;
        }
    }

    pub fn button(&mut self, output: usize, at: (f64, f64), pressed: bool) -> Outcome {
        self.motion(output, at);
        match (self.mode, pressed) {
            (Mode::Point, true) => self.confirm(),
            (Mode::Point, false) => Outcome::Continue,
            (Mode::Area, true) => {
                if let Some(p) = self.point {
                    self.anchor = Some(p);
                    self.dragging = true;
                    self.area = None;
                }
                Outcome::Continue
            }
            (Mode::Area, false) if self.dragging => {
                self.dragging = false;
                self.finish_area()
            }
            (Mode::Area, false) => Outcome::Continue,
        }
    }

    /// Ends the area being made: confirms it, or forgets it if it is a click.
    fn finish_area(&mut self) -> Outcome {
        let current = self.current();
        self.anchor = None;
        match current {
            Some((o, r)) if r.w >= CLICK && r.h >= CLICK => {
                self.area = Some((o, r));
                self.confirm()
            }
            _ => {
                self.area = None;
                Outcome::Continue
            }
        }
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Outcome {
        let step = if shift { 10.0 } else { 1.0 };
        let delta = match key {
            Key::Left => Some((-step, 0.0)),
            Key::Right => Some((step, 0.0)),
            Key::Up => Some((0.0, -step)),
            Key::Down => Some((0.0, step)),
            _ => None,
        };
        if let Some((dx, dy)) = delta {
            // Without a pointer yet, the keyboard's point starts in the
            // middle of the first output.
            let (o, (x, y)) = self.point.unwrap_or_else(|| {
                let f = self.frames.first().copied().unwrap_or(Frame {
                    logical: (1.0, 1.0),
                    buffer: (1, 1),
                });
                (0, (f.logical.0 / 2.0, f.logical.1 / 2.0))
            });
            self.motion(o, (x + dx, y + dy));
            return Outcome::Continue;
        }
        match key {
            Key::Escape => Outcome::Cancel,
            Key::Space if self.mode == Mode::Area => {
                if self.anchor.is_some() {
                    self.finish_area()
                } else {
                    if self.point.is_none() {
                        self.key(Key::Right, false);
                        self.key(Key::Left, false);
                    }
                    self.anchor = self.point;
                    self.dragging = false;
                    self.area = None;
                    Outcome::Continue
                }
            }
            Key::Enter => {
                if self.mode == Mode::Area && self.anchor.is_some() {
                    return self.finish_area();
                }
                self.confirm()
            }
            _ => Outcome::Continue,
        }
    }

    fn confirm(&self) -> Outcome {
        match self.mode {
            Mode::Point => match self.point_in_buffer() {
                Some((o, p)) => Outcome::Point(o, p),
                None => Outcome::Continue,
            },
            Mode::Area => match self.area {
                Some((o, r)) => Outcome::Area(o, self.frames[o].rect_to_buffer(r)),
                None => Outcome::Continue,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames() -> Vec<Frame> {
        vec![
            Frame {
                logical: (640.0, 480.0),
                buffer: (640, 480),
            },
            // A second output at scale 2.
            Frame {
                logical: (400.0, 300.0),
                buffer: (800, 600),
            },
        ]
    }

    #[test]
    fn a_drag_selects_an_area_in_buffer_pixels() {
        let mut s = Select::new(Mode::Area, frames());
        s.motion(1, (10.0, 20.0));
        assert_eq!(s.button(1, (10.0, 20.0), true), Outcome::Continue);
        s.motion(1, (110.0, 70.0));
        let v = s.view(1);
        assert!(v.making);
        assert_eq!(
            v.area,
            Some(Rect {
                x: 10.0,
                y: 20.0,
                w: 100.0,
                h: 50.0
            })
        );
        assert_eq!(s.view(0).area, None);
        assert_eq!(
            s.button(1, (110.0, 70.0), false),
            Outcome::Area(1, (20, 40, 200, 100))
        );
    }

    #[test]
    fn a_drag_backwards_and_off_the_edge() {
        let mut s = Select::new(Mode::Area, frames());
        s.button(0, (600.0, 400.0), true);
        // Past the edge: clamped to the output.
        s.motion(0, (-50.0, -50.0));
        assert_eq!(
            s.button(0, (-50.0, -50.0), false),
            Outcome::Area(0, (0, 0, 600, 400))
        );
    }

    #[test]
    fn a_click_selects_nothing() {
        let mut s = Select::new(Mode::Area, frames());
        s.button(0, (100.0, 100.0), true);
        assert_eq!(s.button(0, (101.0, 102.0), false), Outcome::Continue);
        assert_eq!(s.view(0).area, None);
        assert_eq!(s.key(Key::Enter, false), Outcome::Continue);
        assert_eq!(s.key(Key::Escape, false), Outcome::Cancel);
    }

    #[test]
    fn an_area_with_the_keyboard() {
        let mut s = Select::new(Mode::Area, frames());
        // The point starts in the middle of the first output.
        s.key(Key::Right, false);
        assert_eq!(s.point(), Some((0, (321.0, 240.0))));
        s.key(Key::Space, false);
        for _ in 0..3 {
            s.key(Key::Right, true);
            s.key(Key::Down, true);
        }
        assert_eq!(
            s.key(Key::Enter, false),
            Outcome::Area(0, (321, 240, 30, 30))
        );
    }

    #[test]
    fn a_point_is_picked_by_a_click_or_enter() {
        let mut s = Select::new(Mode::Point, frames());
        assert_eq!(s.key(Key::Enter, false), Outcome::Continue);
        s.motion(1, (100.5, 50.25));
        assert_eq!(s.view(1).point, Some((100.5, 50.25)));
        assert_eq!(s.view(0).point, None);
        assert_eq!(s.key(Key::Enter, false), Outcome::Point(1, (201, 100)));
        assert_eq!(
            s.button(0, (639.9, 479.9), true),
            Outcome::Point(0, (639, 479))
        );
        s.key(Key::Left, true);
        assert_eq!(s.point_in_buffer(), Some((0, (629, 479))));
    }

    #[test]
    fn leaving_an_output_hides_its_point() {
        let mut s = Select::new(Mode::Point, frames());
        s.motion(0, (5.0, 5.0));
        s.leave(0);
        assert_eq!(s.view(0).point, None);
        s.motion(1, (5.0, 5.0));
        s.leave(0);
        assert_eq!(s.view(1).point, Some((5.0, 5.0)));
    }
}
