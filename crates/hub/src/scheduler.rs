//! Runs scheduled actions when they're due.
//!
//! Every few seconds (or right after a schedule changes) the hub looks for schedules whose
//! next run has come. Each is claimed first (its next run moved on, or a one-off switched off)
//! and only then carried out, so a slow workstation can't make it run twice. Something due
//! long ago (the hub was off) is reported as missed rather than run late.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use wsm_protocol::schedule::MISSED_AFTER_MS;
use wsm_protocol::{AgentToHub, HubToAgent, NotifyWhen, Presence, PushNotification, Schedule, ScheduledAction, When, now_ms};

use crate::alerts::AlertEvent;
use crate::state::{Hub, RequestError};

const TICK: Duration = Duration::from_secs(5);
/// Saved commands run for up to 2 minutes on the workstation.
const COMMAND_WAIT: Duration = Duration::from_secs(135);

/// The time zone a weekly schedule is in (falls back to the hub's own).
pub fn zone(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or_else(|_| TimeZone::system())
}

/// The hub's own time zone name, for schedules made without one (e.g. by Siri).
pub fn hub_zone_name() -> String {
    TimeZone::system().iana_name().unwrap_or("UTC").to_string()
}

/// The first run strictly after `after_ms`, or `None` if there won't be another.
pub fn next_run(when: &When, after_ms: u64) -> Option<u64> {
    match when {
        When::Once { at_ms } => (*at_ms > after_ms).then_some(*at_ms),
        When::Weekly { days, minute_of_day, tz } => {
            let tz = zone(tz);
            let now = Timestamp::from_millisecond(after_ms as i64).ok()?.to_zoned(tz.clone());
            let (hour, minute) = ((minute_of_day / 60) as i8, (minute_of_day % 60) as i8);
            let mut date = now.date();
            // Today plus a week covers every weekday at least once.
            for _ in 0..8 {
                let weekday = date.weekday().to_monday_zero_offset() as u8;
                if days.contains(&weekday) {
                    // A time skipped by DST resolves to just after the gap; repeated times run once.
                    let at = date.at(hour, minute, 0, 0).to_zoned(tz.clone()).ok()?.timestamp().as_millisecond();
                    if at > after_ms as i64 {
                        return Some(at as u64);
                    }
                }
                date = date.tomorrow().ok()?;
            }
            None
        }
    }
}

pub async fn run(hub: Arc<Hub>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = hub.schedules_changed.notified() => {}
        }
        let due = match hub.store.schedules() {
            Ok(all) => {
                let now = now_ms();
                all.into_iter().filter(|s| s.enabled && s.next_run_ms.is_some_and(|n| n <= now)).collect::<Vec<_>>()
            }
            Err(e) => {
                tracing::warn!("couldn't read schedules: {e:#}");
                continue;
            }
        };
        for schedule in due {
            fire(&hub, schedule);
        }
    }
}

/// Claim a due schedule, then carry it out in the background.
fn fire(hub: &Arc<Hub>, schedule: Schedule) {
    let now = now_ms();
    let due = schedule.next_run_ms.unwrap_or(now);
    let next = match schedule.when {
        When::Once { .. } => None,
        _ => next_run(&schedule.when, now),
    };
    let claimed = hub.store.update_schedule(&schedule.id, |s| {
        s.next_run_ms = next;
        if matches!(s.when, When::Once { .. }) {
            s.enabled = false;
        }
    });
    if !matches!(claimed, Ok(Some(_))) {
        return; // deleted meanwhile, or the database failed (it'll be tried again)
    }
    let hub = hub.clone();
    tokio::spawn(async move {
        let outcome = if now.saturating_sub(due) > MISSED_AFTER_MS {
            Outcome::Missed
        } else {
            execute(&hub, &schedule).await
        };
        let (ok, text) = outcome.summary(&hub, &schedule);
        tracing::info!(label = %schedule.label, ok, "schedule ran: {text}");
        let _ = hub.store.update_schedule(&schedule.id, |s| {
            s.last_run_ms = Some(now);
            s.last_ok = Some(ok);
            s.last_result = Some(text.clone());
        });
        hub.schedules_updated();
        let tell = match schedule.notify {
            NotifyWhen::Never => false,
            NotifyWhen::OnFailure => !ok,
            NotifyWhen::Always => true,
        };
        if tell {
            let ws = hub.view(&schedule.workstation_id).map(|v| v.info.name).unwrap_or_else(|| "a workstation".into());
            let note = PushNotification {
                title: format!("{} {} on {ws}", if ok { "✅" } else { "⚠️" }, schedule.label),
                body: text,
                tag: Some(format!("schedule:{}", schedule.id)),
                url: Some(format!("#/w/{}", schedule.workstation_id)),
            };
            hub.alert(AlertEvent::ToDevices { devices: vec![schedule.created_by.clone()], note });
        }
    });
}

pub enum Outcome {
    Done(String),
    Failed(String),
    Offline,
    Missed,
}

impl Outcome {
    fn summary(&self, hub: &Hub, s: &Schedule) -> (bool, String) {
        let ws = hub.view(&s.workstation_id).map(|v| v.info.name).unwrap_or_else(|| "The workstation".into());
        match self {
            Outcome::Done(what) => (true, what.clone()),
            Outcome::Failed(why) => (false, format!("Didn't work: {why}")),
            Outcome::Offline => (false, format!("Skipped: {ws} was offline.")),
            Outcome::Missed => (false, "Missed: the hub wasn't running when it was due.".into()),
        }
    }
}

/// Carry out a scheduled action now.
pub async fn execute(hub: &Arc<Hub>, s: &Schedule) -> Outcome {
    let by = format!("schedule “{}” set by {}", s.label, s.created_by_name);
    perform(hub, &s.workstation_id, &s.action, by, false).await
}

/// Do an action on a workstation now, as `by`. `assisted`: Claude set it up, so the agent
/// checks its Claude switches.
pub async fn perform(hub: &Arc<Hub>, id: &str, action: &ScheduledAction, by: String, assisted: bool) -> Outcome {
    let wrap = |m: HubToAgent| if assisted { HubToAgent::Assisted { inner: Box::new(m) } } else { m };
    let request_error = |e: RequestError| match e {
        RequestError::Offline => Outcome::Offline,
        RequestError::UnknownWorkstation => Outcome::Failed("that workstation was removed".into()),
        RequestError::Timeout => Outcome::Failed("the workstation didn't answer in time".into()),
    };
    match action {
        ScheduledAction::Control { control } => {
            let answer = hub
                .request(id, |request_id| {
                    wrap(HubToAgent::Control {
                        request_id,
                        control: control.clone(),
                        requested_by: Some(by),
                    })
                })
                .await;
            match answer {
                Ok(AgentToHub::ControlResult { result: Ok(()), .. }) => {
                    hub.after_control(id, control);
                    Outcome::Done(format!("Done: {}.", control.describe()))
                }
                Ok(AgentToHub::ControlResult { result: Err(e), .. }) | Ok(AgentToHub::Error { message: e, .. }) => {
                    Outcome::Failed(e)
                }
                Ok(_) => Outcome::Failed("unexpected answer from the workstation".into()),
                Err(e) => request_error(e),
            }
        }
        ScheduledAction::RunCommand { name } => {
            let answer = hub
                .request_with_timeout(
                    id,
                    |request_id| {
                        wrap(HubToAgent::RunCommand {
                            args: Default::default(),
                            request_id,
                            name: name.clone(),
                            requested_by: Some(by),
                            background_run: None,
                        })
                    },
                    COMMAND_WAIT,
                )
                .await;
            match answer {
                Ok(AgentToHub::CommandResult { result: Ok(out), .. }) => {
                    let last = out.output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                    let last: String = last.chars().take(160).collect();
                    match (out.timed_out, out.exit_code) {
                        (true, _) => Outcome::Failed("it was stopped after 2 minutes".into()),
                        (false, Some(0)) => Outcome::Done(if last.is_empty() { "Finished.".into() } else { format!("Finished. {last}") }),
                        (false, code) => Outcome::Failed(format!(
                            "exit code {}{}",
                            code.map_or("?".into(), |c| c.to_string()),
                            if last.is_empty() { String::new() } else { format!(". {last}") }
                        )),
                    }
                }
                Ok(AgentToHub::CommandResult { result: Err(e), .. }) | Ok(AgentToHub::Error { message: e, .. }) => {
                    Outcome::Failed(e)
                }
                Ok(_) => Outcome::Failed("unexpected answer from the workstation".into()),
                Err(e) => request_error(e),
            }
        }
        ScheduledAction::Wake => match hub.view(id) {
            None => Outcome::Failed("that workstation was removed".into()),
            Some(v) if v.presence == Presence::Online => Outcome::Done("It was already on.".into()),
            Some(v) if v.info.mac_addresses.is_empty() => Outcome::Failed("it didn't report a network adapter to wake".into()),
            Some(v) => {
                let macs = v.info.mac_addresses.clone();
                match tokio::task::spawn_blocking(move || crate::wol::wake(&macs)).await {
                    Ok(Ok(_)) => Outcome::Done("Sent the wake signal.".into()),
                    Ok(Err(e)) => Outcome::Failed(e),
                    Err(e) => Outcome::Failed(e.to_string()),
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(s: &str) -> u64 {
        s.parse::<Timestamp>().unwrap().as_millisecond() as u64
    }

    fn weekly(days: Vec<u8>, hh: u16, mm: u16, tz: &str) -> When {
        When::Weekly { days, minute_of_day: hh * 60 + mm, tz: tz.into() }
    }

    #[test]
    fn once_runs_only_in_the_future() {
        let at = ms("2026-11-14T22:00:00Z");
        assert_eq!(next_run(&When::Once { at_ms: at }, at - 1), Some(at));
        assert_eq!(next_run(&When::Once { at_ms: at }, at), None);
    }

    #[test]
    fn weekly_picks_the_next_matching_day() {
        // Saturday 14 Nov 2026, 12:00 in Amsterdam (UTC+1).
        let now = ms("2026-11-14T11:00:00Z");
        // Weekdays at 23:00 → Monday 16 Nov 23:00 local = 22:00Z.
        assert_eq!(next_run(&weekly(vec![0, 1, 2, 3, 4], 23, 0, "Europe/Amsterdam"), now), Some(ms("2026-11-16T22:00:00Z")));
        // Saturdays at 18:30 → later today.
        assert_eq!(next_run(&weekly(vec![5], 18, 30, "Europe/Amsterdam"), now), Some(ms("2026-11-14T17:30:00Z")));
        // Saturdays at 09:00 → already passed today, so next week.
        assert_eq!(next_run(&weekly(vec![5], 9, 0, "Europe/Amsterdam"), now), Some(ms("2026-11-21T08:00:00Z")));
        // Exactly now doesn't count: the following week.
        let at = ms("2026-11-14T17:30:00Z");
        assert_eq!(next_run(&weekly(vec![5], 18, 30, "Europe/Amsterdam"), at), Some(ms("2026-11-21T17:30:00Z")));
    }

    #[test]
    fn weekly_follows_daylight_saving() {
        // Every day at 07:00 New York: before and after the switch on 8 March 2026.
        let w = weekly(vec![0, 1, 2, 3, 4, 5, 6], 7, 0, "America/New_York");
        let sat = ms("2026-03-07T13:00:00Z"); // Sat 08:00 EST
        assert_eq!(next_run(&w, sat), Some(ms("2026-03-08T11:00:00Z")), "Sunday 07:00 EDT is 11:00Z");
        // 02:30 doesn't exist on the switch day: it runs just after the gap instead.
        let gap = weekly(vec![6], 2, 30, "America/New_York");
        assert_eq!(next_run(&gap, sat), Some(ms("2026-03-08T07:30:00Z")));
    }

    #[test]
    fn unknown_zones_fall_back_instead_of_failing() {
        let w = weekly(vec![0, 1, 2, 3, 4, 5, 6], 12, 0, "Mars/Olympus_Mons");
        assert!(next_run(&w, ms("2026-11-14T11:00:00Z")).is_some());
    }
}
