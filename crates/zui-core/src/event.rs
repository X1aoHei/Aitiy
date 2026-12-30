use crate::Point;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    Move,
    Down(MouseButton),
    Up(MouseButton),
    Leave,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    pub position: Point,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WheelEvent {
    pub delta_x: f32,
    pub delta_y: f32,
    pub position: Point,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk_code: u32,
    pub is_down: bool,
    pub is_repeat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharEvent {
    pub ch: char,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositionEvent {
    pub text: String,
    pub committed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusEvent {
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Mouse(MouseEvent),
    Wheel(WheelEvent),
    Key(KeyEvent),
    Char(CharEvent),
    Composition(CompositionEvent),
    Focus(FocusEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorIcon {
    #[default]
    Default,
    Pointer,
    Text,
    Move,
    Crosshair,
    ResizeEw,
    ResizeNs,
    /// Hides the OS hardware cursor so the delegate can draw a frame-locked software crosshair.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCommand {
    BeginDrag,
    Minimize,
    Close,
    SetCursor(CursorIcon),
    ResizePhysical(u32, u32),
    SetBoundsPhysical {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventResponse {
    pub handled: bool,
    pub needs_repaint: bool,
}

impl EventResponse {
    pub const IGNORED: Self = Self {
        handled: false,
        needs_repaint: false,
    };

    pub const HANDLED: Self = Self {
        handled: true,
        needs_repaint: true,
    };

    pub fn merge(self, other: Self) -> Self {
        Self {
            handled: self.handled || other.handled,
            needs_repaint: self.needs_repaint || other.needs_repaint,
        }
    }
}
