//! What a person decides about advice: which decisions still stand, and
//! what is said when one no longer does. A real server and the simulation
//! answer alike; making the change itself is up to each.

use std::time::Duration;

use havn_types::{ByteSize, Timestamp};

use super::{Advice, Change, Data, SNOOZE_SECS, Status, Verdict};
use crate::data::apps::{App, Process};
use crate::data::cluster::reasons_text;
use crate::data::{Outcome, Receipt, Refusal, Snapshot, Why};
use crate::format;

impl Data {
    /// The advice to apply, unless it was settled meanwhile.
    pub fn to_apply(&self, id: u32) -> Result<&Advice, Refusal> {
        let advice = self.get(id).ok_or_else(missing)?;
        let settled = match &advice.status {
            Status::Open | Status::Snoozed { .. } => return Ok(advice),
            Status::Applied { by, .. } => format!("{by} already applied this."),
            Status::Dismissed { by, .. } => {
                format!("{by} dismissed this. Reopen it first if it should be applied after all.")
            }
            Status::Withdrawn { why, .. } => {
                format!("The advisor took this advice back: {why}")
            }
        };
        Refusal::err(Why::Conflict, settled)
    }

    /// The advice to undo, unless there is nothing to undo.
    pub fn to_undo(&self, id: u32) -> Result<&Advice, Refusal> {
        let advice = self.get(id).ok_or_else(missing)?;
        let reason = match &advice.status {
            Status::Applied { .. } if advice.verdict == Verdict::Worse => {
                "Havn already undid this, because it made things worse.".to_owned()
            }
            Status::Applied { .. } => return Ok(advice),
            Status::Snoozed { .. } | Status::Dismissed { .. } => {
                let newer = self.advice.iter().find(|other| {
                    other.id != id && other.status.is_pending() && other.key() == advice.key()
                });
                match newer {
                    None => return Ok(advice),
                    Some(newer) => format!(
                        "There is newer advice about the same thing (\"{}\"). Decide on that one; this one stays as it is.",
                        newer.title
                    ),
                }
            }
            Status::Open => "This advice is open: there is nothing to undo.".to_owned(),
            Status::Withdrawn { why, .. } => {
                format!("The advisor took this advice back, so it cannot be reopened: {why}")
            }
        };
        Refusal::err(Why::Conflict, reason)
    }

    /// `by` wants to decide about it tomorrow.
    pub fn snooze(&mut self, id: u32, by: String, now: Timestamp) -> Outcome {
        let advice = self.get_mut(id).ok_or_else(missing)?;
        if advice.status != Status::Open {
            return Refusal::err(
                Why::Conflict,
                "Only open advice can be snoozed. This one was settled meanwhile.",
            );
        }
        advice.status = Status::Snoozed {
            until: now.plus(Duration::from_secs(SNOOZE_SECS)),
            by,
        };
        Ok(Receipt::note(
            "Snoozed until this time tomorrow. It comes back then if the reason is still there.",
        ))
    }

    /// `by` does not want it.
    pub fn dismiss(&mut self, id: u32, by: String, now: Timestamp) -> Outcome {
        let advice = self.get_mut(id).ok_or_else(missing)?;
        if !advice.status.is_pending() {
            return Refusal::err(
                Why::Conflict,
                "This advice was settled meanwhile, so there is nothing to dismiss.",
            );
        }
        advice.status = Status::Dismissed { at: now, by };
        Ok(Receipt::note(
            "Dismissed. The advisor does not bring it up again for a day, unless things get clearly worse.",
        ))
    }

    /// Opens advice again whose snooze is over.
    pub fn end_snoozes(&mut self, now: Timestamp) {
        for advice in &mut self.advice {
            if matches!(advice.status, Status::Snoozed { until, .. } if until <= now) {
                advice.status = Status::Open;
                advice.note =
                    "It was snoozed; the snooze is over and the reason is still there.".to_owned();
            }
        }
    }

    /// `by` applied it: from now on it is measured.
    pub fn applied(&mut self, id: u32, by: String, at: Timestamp) {
        if let Some(advice) = self.get_mut(id) {
            advice.status = Status::Applied { at, by };
            advice.verdict = Verdict::Measuring;
            advice.note.clear();
        }
    }

    /// `by` undid what applying it changed: it is open again.
    pub fn undone(&mut self, id: u32, by: &str) {
        if let Some(advice) = self.get_mut(id) {
            advice.status = Status::Open;
            advice.verdict = Verdict::NotMeasured;
            advice.after.clear();
            advice.note = format!("It was applied and then undone by {by}.");
        }
    }
}

fn missing() -> Refusal {
    Refusal::new(Why::Missing, "That advice is no longer there.")
}

/// Why a piece of advice cannot be applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Unfit {
    pub refusal: Refusal,
    /// Why it is taken back, when it never will be: what it is about is
    /// gone, or was changed meanwhile.
    pub withdrawn: Option<String>,
}

impl From<Refusal> for Unfit {
    fn from(refusal: Refusal) -> Self {
        Self {
            refusal,
            withdrawn: None,
        }
    }
}

/// What `advice` would change, unless something stands in the way. Whether
/// a server has room is for the caller to find out.
pub fn check_apply<'a>(
    data: &'a Snapshot,
    advice: &Advice,
) -> Result<(&'a App, &'a Process), Unfit> {
    let subject = advice.subject();
    if advice.change == Change::Nothing {
        return Err(nothing_to_change().into());
    }
    let Some(app) = data.app(&advice.app) else {
        return Err(Unfit {
            refusal: Refusal::new(
                Why::Missing,
                format!(
                    "{} was deleted, so this advice was withdrawn. Nothing was changed.",
                    advice.app
                ),
            ),
            withdrawn: Some(format!("{} no longer exists.", advice.app)),
        });
    };
    let Some(process) = app.process(&advice.process) else {
        return Err(Unfit {
            refusal: Refusal::new(
                Why::Missing,
                format!(
                    "{subject} no longer exists, so this advice was withdrawn. Nothing was changed."
                ),
            ),
            withdrawn: Some(format!("{subject} no longer exists.")),
        });
    };
    if let Some(refusal) = not_now(data, app) {
        return Err(refusal.into());
    }
    if !advice.change.still_fits(process) {
        return Err(advice.outdated(&advice.change.as_it_is(process)));
    }
    if let Change::Replicas { to, .. } = advice.change
        && (to < process.min || to > process.max)
    {
        let refusal = Refusal::new(
            Why::Refused,
            format!(
                "{subject} may have {} to {} replicas; {to} is outside that. Change the bounds first.",
                process.min, process.max
            ),
        );
        return Err(refusal.into());
    }
    Ok((app, process))
}

/// What undoing `advice` puts back, unless the process of `app` is no
/// longer as the advice left it.
pub fn check_undo<'a>(
    data: &Snapshot,
    advice: &Advice,
    app: &'a App,
) -> Result<&'a Process, Refusal> {
    let subject = advice.subject();
    if data.active_deploy(&app.name).is_some() {
        return Refusal::err(
            Why::Conflict,
            format!(
                "A deploy of {} is running. Undo this once it is done.",
                app.name
            ),
        );
    }
    let Some(process) = app.process(&advice.process) else {
        return Refusal::err(
            Why::Missing,
            format!("{subject} no longer exists, so there is nothing to put back."),
        );
    };
    if advice.change == Change::Nothing {
        return Refusal::err(
            Why::Refused,
            "This advice changed nothing, so there is nothing to undo.",
        );
    }
    if !advice.change.in_place(process) {
        return Err(advice.changed_again(process));
    }
    Ok(process)
}

/// Why nothing the advisor offers for `app` can be applied right now, if
/// something stands in the way.
pub fn not_now(data: &Snapshot, app: &App) -> Option<Refusal> {
    if data.active_deploy(&app.name).is_some() {
        return Some(Refusal::new(
            Why::Conflict,
            format!(
                "A deploy of {} is running. Apply this once it is done.",
                app.name
            ),
        ));
    }
    app.stopped.then(|| {
        Refusal::new(
            Why::Refused,
            format!("{} is stopped. Start it first.", app.name),
        )
    })
}

pub fn nothing_to_change() -> Refusal {
    Refusal::new(
        Why::Refused,
        "There is nothing here that Havn can change by itself.",
    )
}

impl Advice {
    /// It no longer fits: what it would change is something else by `now`.
    pub fn outdated(&self, now: &str) -> Unfit {
        let subject = self.subject();
        Unfit {
            refusal: Refusal::new(
                Why::Conflict,
                format!(
                    "{subject} was changed since this advice was made ({now}), so it no longer fits and was withdrawn. Nothing was changed."
                ),
            ),
            withdrawn: Some(format!("{subject} was changed by hand since ({now}).")),
        }
    }

    /// It cannot be undone: someone changed the same thing since.
    pub fn changed_again(&self, process: &Process) -> Refusal {
        Refusal::new(
            Why::Conflict,
            format!(
                "{} was changed again since this advice was applied ({}). Undoing would overwrite that; change it by hand instead.",
                self.subject(),
                self.change.as_it_is(process)
            ),
        )
    }

    /// No server can take what it asks for. `reasons` names each server and
    /// says why not.
    pub fn no_room(&self, reasons: &[(String, String)]) -> Refusal {
        Refusal::new(
            Why::NoRoom,
            format!(
                "No server has room for another {}: {}. Nothing was changed; the advice stays open.",
                self.subject(),
                reasons_text(reasons)
            ),
        )
    }

    /// Refuses to raise the memory of its replicas from `from` to `to` each
    /// when a server they are on does not have that much more free.
    pub fn check_memory(
        &self,
        data: &Snapshot,
        from: ByteSize,
        to: ByteSize,
    ) -> Result<(), Refusal> {
        let extra = to.bytes().saturating_sub(from.bytes());
        let mut short = Vec::new();
        for node in &data.cluster.nodes {
            let replicas = data.cluster.of_process(&self.app, &self.process);
            let here = replicas.filter(|c| c.node == node.name).count() as u64;
            let free = data.cluster.free_memory(node, &data.databases);
            if here > 0 && free < extra * here {
                let why = format!(
                    "has {} free and would need {}",
                    format::bytes(ByteSize(free)),
                    format::bytes(ByteSize(extra * here))
                );
                short.push((node.name.clone(), why));
            }
        }
        if short.is_empty() {
            Ok(())
        } else {
            Err(self.no_room(&short))
        }
    }

    /// There is no room to put back the replica that applying it took away.
    pub fn no_room_to_undo(&self) -> Refusal {
        Refusal::new(
            Why::NoRoom,
            format!(
                "No server has room for the replica of {} any more. Nothing was changed.",
                self.subject()
            ),
        )
    }
}
