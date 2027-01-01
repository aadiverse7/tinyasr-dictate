use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Recording,
    Transcribing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Toggle,
    PushToTalk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    SetMode(Mode),
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    idle_icon: Icon,
    recording_icon: Icon,
    transcribing_icon: Icon,
    toggle_item: CheckMenuItem,
    ptt_item: CheckMenuItem,
    toggle_id: MenuId,
    ptt_id: MenuId,
    quit_id: MenuId,
    status: Status,
    mode: Mode,
}

impl Tray {
    pub fn new(default_mode: Mode) -> Result<Self, Box<dyn std::error::Error>> {
        let idle_icon = make_circle_icon([0x0E, 0xA5, 0xE9], [0xFF, 0xFF, 0xFF])?; // sky blue
        let recording_icon = make_circle_icon([0xEF, 0x44, 0x44], [0xFF, 0xFF, 0xFF])?; // red
        let transcribing_icon = make_circle_icon([0xF5, 0x9E, 0x0B], [0x1F, 0x29, 0x37])?; // amber

        let menu = Menu::new();
        let label = MenuItem::new("TinyASR (en) — Left Alt + H", false, None);
        let sep1 = PredefinedMenuItem::separator();
        let toggle_item = CheckMenuItem::new(
            "Mode: Toggle (tap start/stop)",
            true,
            default_mode == Mode::Toggle,
            None,
        );
        let ptt_item = CheckMenuItem::new(
            "Mode: Push-to-Talk (hold)",
            true,
            default_mode == Mode::PushToTalk,
            None,
        );
        let sep2 = PredefinedMenuItem::separator();
        let quit = MenuItem::new("Quit", true, None);

        let toggle_id = toggle_item.id().clone();
        let ptt_id = ptt_item.id().clone();
        let quit_id = quit.id().clone();

        menu.append(&label)?;
        menu.append(&sep1)?;
        menu.append(&toggle_item)?;
        menu.append(&ptt_item)?;
        menu.append(&sep2)?;
        menu.append(&quit)?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(tooltip_for(Status::Idle, default_mode))
            .with_icon(idle_icon.clone())
            .build()?;

        Ok(Self {
            icon,
            idle_icon,
            recording_icon,
            transcribing_icon,
            toggle_item,
            ptt_item,
            toggle_id,
            ptt_id,
            quit_id,
            status: Status::Idle,
            mode: default_mode,
        })
    }

    pub fn set_status(&mut self, status: Status) {
        if self.status == status {
            return;
        }
        self.status = status;
        let icon = match status {
            Status::Idle => &self.idle_icon,
            Status::Recording => &self.recording_icon,
            Status::Transcribing => &self.transcribing_icon,
        };
        let _ = self.icon.set_icon(Some(icon.clone()));
        let _ = self.icon.set_tooltip(Some(tooltip_for(status, self.mode)));
    }

    /// Surfaces a non-fatal runtime error (e.g. mic permission or transcription failure) in the
    /// tray tooltip so release builds (which hide the console) do not fail silently.
    pub fn set_error_tooltip(&mut self, message: &str) {
        // Win32 NOTIFYICONDATAW::szTip holds at most 127 UTF-16 code units + NUL.
        let full = format!("TinyASR Dictate — Error: {message}");
        let truncated: String = full.chars().take(120).collect();
        let _ = self.icon.set_tooltip(Some(truncated));
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.toggle_item.set_checked(mode == Mode::Toggle);
        self.ptt_item.set_checked(mode == Mode::PushToTalk);
        let _ = self
            .icon
            .set_tooltip(Some(tooltip_for(self.status, self.mode)));
    }

    pub fn poll_actions(&self, out: &mut Vec<TrayAction>) {
        out.clear();
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == self.quit_id {
                out.push(TrayAction::Quit);
            } else if ev.id == self.toggle_id {
                out.push(TrayAction::SetMode(Mode::Toggle));
            } else if ev.id == self.ptt_id {
                out.push(TrayAction::SetMode(Mode::PushToTalk));
            }
        }
    }
}

fn tooltip_for(status: Status, mode: Mode) -> &'static str {
    match (status, mode) {
        (Status::Idle, Mode::Toggle) => "TinyASR Dictate — Idle (Toggle: Left Alt + H)",
        (Status::Idle, Mode::PushToTalk) => "TinyASR Dictate — Idle (Hold: Left Alt + H)",
        (Status::Recording, Mode::Toggle) => "TinyASR Dictate — Recording… (Left Alt + H to stop)",
        (Status::Recording, Mode::PushToTalk) => "TinyASR Dictate — Recording… (release to stop)",
        (Status::Transcribing, _) => "TinyASR Dictate — Transcribing…",
    }
}

/// Generates a crisp 32x32 anti-aliased RGBA circular tray icon with a dark outline and inner dot.
fn make_circle_icon(fill: [u8; 3], dot: [u8; 3]) -> Result<Icon, tray_icon::BadIcon> {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    let c = (SIZE as f32 - 1.0) * 0.5;
    let r_outer = 14.0_f32;
    let r_inner = 12.0_f32;
    let r_dot = 4.5_f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let d = (dx * dx + dy * dy).sqrt();

            let alpha_outer = (r_outer + 0.5 - d).clamp(0.0, 1.0);
            if alpha_outer <= 0.0 {
                continue;
            }

            let t_fill = (r_inner + 0.5 - d).clamp(0.0, 1.0);
            let t_dot = (r_dot + 0.5 - d).clamp(0.0, 1.0);

            let border = [17.0_f32, 24.0_f32, 39.0_f32];
            let mut rgb = [0.0_f32; 3];
            for i in 0..3 {
                let base = border[i] * (1.0 - t_fill) + fill[i] as f32 * t_fill;
                rgb[i] = base * (1.0 - t_dot) + dot[i] as f32 * t_dot;
            }

            let idx = ((y * SIZE + x) * 4) as usize;
            rgba[idx] = rgb[0].round() as u8;
            rgba[idx + 1] = rgb[1].round() as u8;
            rgba[idx + 2] = rgb[2].round() as u8;
            rgba[idx + 3] = (alpha_outer * 255.0).round() as u8;
        }
    }

    Icon::from_rgba(rgba, SIZE, SIZE)
}
