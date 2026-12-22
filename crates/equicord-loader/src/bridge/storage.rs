use std::fs;
use std::path::Path;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{Builder, JoinHandle};

use crate::log;

pub(super) const LOGGER: &str = "MessageLoggerEnhanced";

pub(super) fn write(owner: &str, path: &Path, json: String) {
    let tmp = path.with_extension("json.tmp");
    let written = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&tmp, json))
        .and_then(|()| fs::rename(&tmp, path));
    if let Err(err) = written {
        let _ = fs::remove_file(tmp);
        log(&format!("{owner}: storage could not be saved: {err}"));
    }
}

// QuickJS reads its own in-memory store. Every save is a complete snapshot,
// so only the newest waiting snapshot needs to survive a slow disk write.
#[derive(Default)]
pub(super) struct HistoryWriter {
    pending: Arc<Mutex<Option<String>>>,
    worker: Option<(SyncSender<()>, JoinHandle<()>)>,
}

impl HistoryWriter {
    pub(super) fn save(&mut self, path: &Path, json: String) {
        if self.worker.is_none() {
            let (wake, rx) = sync_channel(1);
            let pending = self.pending.clone();
            let target = path.to_owned();
            let thread = Builder::new().name("equicord-history".into()).spawn(move || {
                while rx.recv().is_ok() {
                    let next = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(json) = next {
                        write(LOGGER, &target, json);
                    }
                }
            });
            let Ok(thread) = thread else {
                log("MessageLoggerEnhanced: could not start storage thread, saving synchronously");
                return write(LOGGER, path, json);
            };
            self.worker = Some((wake, thread));
        }
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(json);
        // A full channel already has a wakeup for the latest snapshot.
        if let Some((wake, _)) = &self.worker
            && let Err(TrySendError::Disconnected(())) = wake.try_send(())
        {
            self.finish();
            if let Some(json) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
                write(LOGGER, path, json);
            }
        }
    }

    pub(super) fn finish(&mut self) {
        let Some((wake, thread)) = self.worker.take() else {
            return;
        };
        drop(wake);
        if thread.join().is_err() {
            log("MessageLoggerEnhanced: storage thread stopped unexpectedly");
        }
    }
}

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        self.finish();
    }
}
