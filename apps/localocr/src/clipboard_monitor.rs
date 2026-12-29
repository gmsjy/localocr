use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use crate::controller::AppController;
use crate::paste;
use crate::settings::AppSettings;

pub fn start(settings: Arc<RwLock<AppSettings>>, controller: AppController) {
    let _ = thread::Builder::new()
        .name("localocr-clipboard-monitor".to_string())
        .spawn(move || {
            let mut last_sequence = paste::clipboard_sequence_number();
            loop {
                thread::sleep(Duration::from_millis(350));
                let sequence = paste::clipboard_sequence_number();
                if sequence == last_sequence {
                    continue;
                }
                last_sequence = sequence;
                let enabled = settings
                    .read()
                    .map(|s| s.record_clipboard_text && !s.history_paused)
                    .unwrap_or(false);
                if !enabled {
                    continue;
                }
                let Some(text) = paste::read_clipboard_text() else {
                    continue;
                };
                if text.trim().is_empty() || paste::is_recent_self_write(&text) {
                    continue;
                }
                controller.add_clipboard_history(text);
            }
        });
}
