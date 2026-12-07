//! Maps a validated config action to one adapter call or Lumora command.
//! The action always comes from the host's own config, never from a phone.
//! Timeouts and the one-at-a-time rule live in the caller (`ws.rs`).

use crate::adapter::{Adapter, MediaKey};
use crate::control::LumoraCmd;
use crate::errors::{ActionError, ActionResult};
use crate::keys::parse_hotkey;
use crate::services::Catalog;
use crate::validate::Action;

pub fn run_action(action: &Action, adapter: &dyn Adapter, catalog: &dyn Catalog, lumora: &dyn Fn(LumoraCmd) -> ActionResult) -> ActionResult {
    let unknown = || ActionError::failed("This button has an action the PC does not know.");
    match action {
        Action::App { app_id } => match catalog.get(app_id) {
            Some(app) => adapter.launch_app(&app),
            None => Err(ActionError::new("not-found", format!("This app isn't installed on {} any more.", adapter.pc_name()))
                .hint("Edit the tile to pick another app.")),
        },
        Action::Url { url } => adapter.open_url(url),
        Action::Hotkey { keys, .. } => adapter.send_hotkey(&parse_hotkey(keys).map_err(|_| unknown())?),
        Action::Media { key } => adapter.media(MediaKey::parse(key).ok_or_else(unknown)?),
        Action::Text { text } => adapter.type_text(text),
        Action::System { cmd } if cmd == "lock" => adapter.lock(),
        Action::System { .. } => Err(unknown()),
        Action::Folder { .. } | Action::Photo | Action::Widget { .. } => Err(ActionError::failed("This button opens on the phone, not the PC.")),
        Action::Lumora { cmd } => lumora(cmd.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{AppEntry, FakeAdapter};
    use crate::services::fake;
    use std::sync::Mutex;

    #[test]
    fn dispatches_each_action_to_the_fake() {
        let app = AppEntry { app_id: "app_aaaaaaaaaaaaaaaaaaaaaaaa".into(), name: "Thing".into(), launch: String::new(), icon: String::new() };
        let a = FakeAdapter::default();
        let cat = fake::Apps(vec![app.clone()]);
        let sent = Mutex::new(Vec::new());
        let lumora = |c: LumoraCmd| {
            sent.lock().unwrap().push(c);
            Ok(())
        };
        let run = |act: Action| run_action(&act, &a, &cat, &lumora);
        run(Action::App { app_id: app.app_id.clone() }).unwrap();
        run(Action::Url { url: "https://example.com/".into() }).unwrap();
        run(Action::Hotkey { keys: "ctrl+shift+m".into(), toggle: false, on_air: false }).unwrap();
        run(Action::Media { key: "volup".into() }).unwrap();
        run(Action::Media { key: "playpause".into() }).unwrap();
        run(Action::Text { text: "hi".into() }).unwrap();
        run(Action::System { cmd: "lock".into() }).unwrap();
        run(Action::Lumora { cmd: LumoraCmd::ToggleMic }).unwrap();
        assert_eq!(
            a.calls(),
            ["launch_app app_aaaaaaaaaaaaaaaaaaaaaaaa", "open_url https://example.com/", "send_hotkey ctrl+shift+m", "media volup", "media playpause", "type_text hi", "lock"]
        );
        assert_eq!(*sent.lock().unwrap(), [LumoraCmd::ToggleMic]);

        assert_eq!(run(Action::App { app_id: "app_bbbbbbbbbbbbbbbbbbbbbbbb".into() }).unwrap_err().code, "not-found");
        assert_eq!(run(Action::Photo).unwrap_err().code, "failed");
        assert_eq!(run(Action::Folder { children: vec![] }).unwrap_err().code, "failed");
        assert_eq!(run(Action::System { cmd: "shutdown".into() }).unwrap_err().code, "failed");
        assert_eq!(a.calls().len(), 7, "failures sent nothing");
    }
}
