use crate::{Event, EventResponse, WindowCommand};

/// Context passed during event dispatch so widgets can emit window commands
/// or request repaints without coupling to a specific OS backend.
#[derive(Default)]
pub struct EventCtx {
    pub commands: Vec<WindowCommand>,
    pub needs_repaint: bool,
}

impl EventCtx {
    pub fn push_command(&mut self, cmd: WindowCommand) {
        self.commands.push(cmd);
    }

    pub fn request_repaint(&mut self) {
        self.needs_repaint = true;
    }
}

/// Marker trait for interactive event dispatch; concrete Widget trait lives in `zui-widgets`
/// or `zui-render` where `CanvasBackend` is in scope.
pub trait EventHandler {
    fn on_event(&mut self, _event: &Event, _ctx: &mut EventCtx) -> EventResponse {
        EventResponse::IGNORED
    }
}
