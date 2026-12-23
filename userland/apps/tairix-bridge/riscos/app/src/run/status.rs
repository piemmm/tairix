//! A session's status window, the Task Manager's view of it
//! (`tairix_riscos_app::tasks`), while it is open: a session runs with none,
//! and has one once it has something to tell the user or they ask for it.

use alloc::format;
use alloc::string::String;

use tairix_abi::driver::display::MAX_DAMAGE_RECTS;
use tairix_abi::window_ipc::{CursorShape, WindowEvent, WindowSizing};
use tairix_display::fitted_damage;
use tairix_geometry::{Rect, Region, Scale};
use tairix_raster::Surface;
use tairix_riscos_app::tasks::Tasks;
use tairix_riscos_app::APP_NAME;
use tairix_theme::Theme;
use tairix_window::app::{self, Fitted, WindowPane};

use crate::front::Client;
use crate::session::Around;

/// The window, and what of it is to be painted.
pub struct StatusWindow {
    pane: WindowPane,
    surface: Surface,
    /// It is to be painted whole.
    owed: bool,
    /// What else of it is to be painted again.
    damage: Region,
    /// Its pointer is the desktop's busy one.
    busy: bool,
    /// The user has not put it out of sight.
    on_show: bool,
}

impl StatusWindow {
    /// The window of `tasks`.
    ///
    /// # Errors
    ///
    /// Why it could not be opened.
    pub fn open(around: &mut Around<'_>, tasks: &Tasks) -> Result<Self, String> {
        let (width, height) = tasks.extent(around.desktop.scale(), around.theme);
        let surface = Surface::new(width, height).ok_or("no memory for its window")?;
        let pane = WindowPane::open(
            around.client,
            around.endpoint,
            &app::mode_for(width, height),
            &tasks.title(),
            WindowSizing::Fixed,
        )
        .map_err(|err| format!("its window could not be opened ({err})"))?;
        Ok(Self {
            pane,
            surface,
            owed: true,
            damage: Region::with_budget(MAX_DAMAGE_RECTS),
            busy: false,
            on_show: true,
        })
    }

    /// Its id.
    pub const fn id(&self) -> u64 {
        self.pane.id()
    }

    /// Whether the user can see it, or could but for what is in front of it.
    pub const fn on_show(&self) -> bool {
        self.on_show
    }

    /// It is to be painted whole.
    pub const fn owe(&mut self) {
        self.owed = true;
    }

    /// The parts of it `damage` names are to be painted again.
    pub fn owe_parts(&mut self, damage: &Region) {
        for rect in damage.rects() {
            self.damage.add(*rect);
        }
    }

    /// What `event`, one of its own, says of its frames and of its being on
    /// show taken.
    pub fn told(&mut self, event: &WindowEvent) {
        self.on_show = event.on_show().unwrap_or(self.on_show);
        match event {
            WindowEvent::ContentReleased { .. } => self.pane.release_frames(),
            WindowEvent::RedrawRequested { .. } => self.owed = true,
            _ => {}
        }
    }

    /// Its pointer the desktop's busy one while `busy`. A refusal is said
    /// once, not asked again.
    pub fn point_busy(&mut self, client: &mut Client, busy: bool) {
        if busy == self.busy {
            return;
        }
        self.busy = busy;
        let shape = if busy {
            CursorShape::Busy
        } else {
            CursorShape::Arrow
        };
        if let Err(err) = client.set_cursor(self.pane.id(), shape) {
            app::report(
                APP_NAME,
                format_args!("a session's pointer could not be set ({err})"),
            );
        }
    }

    /// A present held back for a frame that came back.
    pub fn frame_returned(&mut self, client: &mut Client) {
        if let Err(err) = self.pane.present_deferred(client, &self.surface) {
            report_unpresented(err);
        }
    }

    /// Everything owed of `tasks` painted and presented, sized to what it
    /// shows.
    pub fn paint(
        &mut self,
        client: &mut Client,
        (scale, theme): (Scale, &Theme),
        tasks: &mut Tasks,
    ) {
        if !self.owed && self.damage.is_empty() && !tasks.owes() {
            return;
        }
        let (width, height) = tasks.extent(scale, theme);
        if (width, height) != (self.surface.width(), self.surface.height()) {
            let Some(fresh) = Surface::new(width, height) else {
                app::report(APP_NAME, "no memory to resize a session's window");
                return;
            };
            match self.pane.resize(client, &app::mode_for(width, height)) {
                Fitted::Adopted => self.surface = fresh,
                Fitted::Deferred => return,
                Fitted::Kept => app::report(APP_NAME, app::SIZE_KEPT),
            }
            self.owed = true;
        }
        if core::mem::take(&mut self.owed) {
            let (width, height) = (self.surface.width(), self.surface.height());
            self.damage.add(Rect::new(0, 0, width, height));
        }
        tasks.render(&mut self.surface, scale, theme, &mut self.damage);
        let painted = fitted_damage(&self.damage);
        self.damage.clear();
        let presented = painted.map(|list| self.pane.present_list(client, &self.surface, &list));
        if let Some(Err(err)) = presented {
            report_unpresented(err);
        }
    }

    /// Closed.
    pub fn close(self, client: &mut Client) {
        let _ = self.pane.close(client);
    }
}

fn report_unpresented(err: tairix_abi::Errno) {
    app::report(
        APP_NAME,
        format_args!("a session's window could not be presented ({err})"),
    );
}
