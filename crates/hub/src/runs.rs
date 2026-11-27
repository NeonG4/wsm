//! Saved commands started from a phone "in the background": the phone gets an answer right
//! away and a push notification when the command ends. Kept in memory (the last few only).

use std::collections::VecDeque;
use std::sync::Mutex;

use wsm_protocol::{CommandOutput, CommandRun, now_ms};

/// How many finished or running runs are remembered in total.
const KEEP: usize = 50;
/// The agent gives up on a background command after a day; after this we stop waiting too.
const GIVE_UP_MS: u64 = 25 * 60 * 60 * 1000;

struct Entry {
    run: CommandRun,
    /// The phone that started it, which gets the "finished" notification.
    device_id: String,
}

#[derive(Default)]
pub struct Runs {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    entries: VecDeque<Entry>,
}

impl Runs {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a new run before asking the agent to start it.
    pub fn start(&self, workstation_id: &str, name: &str, device_id: &str) -> CommandRun {
        let mut inner = self.lock();
        inner.next_id += 1;
        let run = CommandRun {
            id: inner.next_id,
            workstation_id: workstation_id.to_string(),
            name: name.to_string(),
            started_ms: now_ms(),
            finished_ms: None,
            output: None,
            lost: false,
        };
        inner.entries.push_back(Entry { run: run.clone(), device_id: device_id.to_string() });
        while inner.entries.len() > KEEP {
            inner.entries.pop_front();
        }
        run
    }

    /// The agent refused or never answered: forget the run.
    pub fn forget(&self, run_id: u64) {
        self.lock().entries.retain(|e| e.run.id != run_id);
    }

    /// The agent says the run ended. Only accepted from the workstation it was started on, once.
    /// Returns the finished run and the phone to tell.
    pub fn finish(&self, workstation_id: &str, run_id: u64, output: CommandOutput) -> Option<(CommandRun, String)> {
        let mut inner = self.lock();
        let entry = inner
            .entries
            .iter_mut()
            .find(|e| e.run.id == run_id && e.run.workstation_id == workstation_id && e.run.finished_ms.is_none())?;
        entry.run.finished_ms = Some(now_ms());
        entry.run.output = Some(output);
        Some((entry.run.clone(), entry.device_id.clone()))
    }

    /// Runs on one workstation, newest first.
    pub fn list(&self, workstation_id: &str) -> Vec<CommandRun> {
        let now = now_ms();
        let mut inner = self.lock();
        for e in inner.entries.iter_mut() {
            if e.run.finished_ms.is_none() && now.saturating_sub(e.run.started_ms) > GIVE_UP_MS {
                e.run.lost = true;
            }
        }
        inner.entries.iter().rev().filter(|e| e.run.workstation_id == workstation_id).map(|e| e.run.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> CommandOutput {
        CommandOutput { exit_code: Some(0), output: "done".into(), timed_out: false }
    }

    #[test]
    fn finish_once_and_only_from_the_right_workstation() {
        let runs = Runs::default();
        let run = runs.start("ws1", "Backup", "phone");
        assert!(runs.finish("ws2", run.id, ok()).is_none(), "another workstation can't finish it");
        let (done, device) = runs.finish("ws1", run.id, ok()).unwrap();
        assert_eq!(device, "phone");
        assert!(done.finished_ms.is_some());
        assert!(runs.finish("ws1", run.id, ok()).is_none(), "only once");
        assert_eq!(runs.list("ws1").len(), 1);
        assert!(runs.list("ws2").is_empty());
    }

    #[test]
    fn newest_first_and_bounded() {
        let runs = Runs::default();
        for i in 0..(KEEP + 5) {
            runs.start("ws", &format!("c{i}"), "p");
        }
        let list = runs.list("ws");
        assert_eq!(list.len(), KEEP);
        assert_eq!(list[0].name, format!("c{}", KEEP + 4));
        let first = list[0].id;
        runs.forget(first);
        assert_ne!(runs.list("ws")[0].id, first);
    }
}
