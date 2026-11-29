//! Power mode types (shared by every platform; switching lives in power.rs
//! on Windows).

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    Saver,
    #[default]
    Balanced,
    Performance,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Saver, Mode::Balanced, Mode::Performance];
    pub fn label(self) -> &'static str {
        match self {
            Mode::Saver => "Power saver",
            Mode::Balanced => "Balanced",
            Mode::Performance => "Performance",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The current mode; None = some other plan the user picked themselves.
    pub mode: Option<Mode>,
    /// Name of the active Windows power plan.
    pub plan_name: String,
    /// Switched to Performance because a game is in front.
    pub game_boost: bool,
}
