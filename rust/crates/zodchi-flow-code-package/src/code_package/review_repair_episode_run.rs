// Production adapter for the private reviewer-repair episode.
use super::super::{
    review_repair_checks::{rr_checks_step, RrCheckError, RrCheckKey, RrCheckResult},
    review_repair_writer::{RrWriterOutcome, RrWriterSource},
    *,
};
use super::review_repair_fix::{
    classify_rr_fix, rr_retain_failed, rr_save_fix_progress, RrFixAction, RrFixAllowance,
    RrFixInput, RrFixStop,
};
use super::{
    rr_checked_effect, RrApplied, RrChecked, RrCheckpoint, RrEpisodeId, RrEpisodePort, RrFixed,
    RrReceiptId,
};

struct RunEpisode<'a> {
    run: &'a mut Run,
    allowance: RrFixAllowance,
    last_fix: Option<RrReceiptId>,
    step: String,
}

fn comparison_tail(bytes: &[u8]) -> String {
    const LIMIT: usize = 8192;
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= LIMIT {
        return text.into_owned();
    }
    let mut start = text.len() - LIMIT;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("... ({start} bytes before)\n{}", &text[start..])
}

impl RunEpisode<'_> {
    fn failure_shape(&self, result: &Value) -> Result<Vec<(Value, Value, String)>> {
        let logs = self.run.journal.file("logs");
        let logs = logs
            .canonicalize()
            .map_err(|_| GatewayError("Missing repair logs.".into()))?;
        let mut places = self.run.private_places();
        if let Some(checkout) = result["checkout"].as_str() {
            places.push((checkout.to_string(), "<tmp>"));
        }
        let mut shape = Vec::new();
        for entry in result["evidence"].as_array().into_iter().flatten() {
            if entry["exitCode"] == 0 {
                continue;
            }
            let path = entry["log"]
                .as_str()
                .map(Path::new)
                .filter(|path| path.is_file())
                .and_then(|path| path.canonicalize().ok())
                .filter(|path| path.starts_with(&logs))
                .ok_or_else(|| GatewayError("Missing repair comparison log.".into()))?;
            let path = path
                .to_str()
                .ok_or_else(|| GatewayError("Invalid repair comparison log.".into()))?;
            let bytes = std::fs::read(path)
                .map_err(|_| GatewayError("Cannot read repair comparison log.".into()))?;
            shape.push((
                entry["command"].clone(),
                entry["exitCode"].clone(),
                checks::sanitize(&comparison_tail(&bytes), &places),
            ));
        }
        Ok(shape)
    }

    fn decide(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        used: u32,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<RrFixAction> {
        let tree = failed.result["tree"]
            .as_str()
            .ok_or_else(|| GatewayError("Missing repair tree.".into()))?;
        let key = RrCheckKey {
            round: episode.round,
            fixes_used: used,
            parent: &episode.parent,
            tree,
            apply_seq: episode.apply.seq,
            apply_digest: &episode.apply.digest,
            last_fix: self
                .last_fix
                .as_ref()
                .map(|id| (id.seq, id.digest.as_str())),
        };
        let input = RrFixInput {
            episode,
            key: &key,
            failed: &failed.done,
            result: &failed.result,
            previous: history.iter().rev().nth(1).map(|(_, result)| result),
            wave: self.run.args.wave,
            budgeted: self.run.args.budget().is_some(),
        };
        let mut action = classify_rr_fix(&self.run.journal, &input, &self.allowance)?;
        if matches!(action, RrFixAction::MeasureProgress) {
            let previous = input
                .previous
                .ok_or_else(|| GatewayError("Missing prior repair check.".into()))?;
            let no_progress = self.failure_shape(previous)? == self.failure_shape(input.result)?;
            rr_save_fix_progress(&mut self.run.journal, &input, no_progress)?;
            action = classify_rr_fix(&self.run.journal, &input, &self.allowance)?;
        }
        Ok(action)
    }

    fn stop(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        used: u32,
        history: &[(Option<String>, Value)],
        stop: RrFixStop,
    ) -> RrCheckResult<()> {
        self.run.keep_claim = true;
        self.run
            .owns(&failed.step)
            .map_err(|_| RrCheckError::Stopped)?;
        let tree = failed.result["tree"]
            .as_str()
            .ok_or_else(|| GatewayError("Missing repair tree.".into()))?;
        let key = RrCheckKey {
            round: episode.round,
            fixes_used: used,
            parent: &episode.parent,
            tree,
            apply_seq: episode.apply.seq,
            apply_digest: &episode.apply.digest,
            last_fix: self
                .last_fix
                .as_ref()
                .map(|id| (id.seq, id.digest.as_str())),
        };
        let input = RrFixInput {
            episode,
            key: &key,
            failed: &failed.done,
            result: &failed.result,
            previous: history.iter().rev().nth(1).map(|(_, result)| result),
            wave: self.run.args.wave,
            budgeted: self.run.args.budget().is_some(),
        };
        let project = if self.run.args.isolated {
            self.run
                .project
                .as_ref()
                .ok_or_else(|| GatewayError("Missing isolated destination.".into()))?
        } else {
            &self.run.git
        };
        let pin = rr_retain_failed(
            project,
            &self.run.git,
            &mut self.run.journal,
            &input,
            stop,
            &self.run.args.label,
        )?;
        self.run.out.insert("candidate".into(), pin);
        self.run.out.insert(
            "status".into(),
            json!(if stop == RrFixStop::Wait {
                "waiting"
            } else {
                "stopped"
            }),
        );
        self.run.out.insert("stoppedAt".into(), json!(failed.step));
        if stop == RrFixStop::Wait {
            let question = if used == 3 {
                "All three fixes were used. Close or redefine the package."
            } else {
                "The repair allowance is exhausted. Grant additional fixes or close the package."
            };
            self.run.out.insert("question".into(), json!(question));
        }
        Err(RrCheckError::Stopped)
    }
}

impl RrEpisodePort for RunEpisode<'_> {
    fn check(&mut self, key: &RrCheckKey<'_>) -> RrCheckResult<RrCheckpoint> {
        let step = rr_checks_step(key.round, key.fixes_used);
        self.step = step.clone();
        if self.run.journal.attempt(&step) != 1 {
            return Err(GatewayError("Invalid repair check attempt.".into()).into());
        }
        let result = self
            .run
            .rr_check_candidate(key)
            .map_err(|_| RrCheckError::Stopped)?;
        let rows = self.run.journal.all("done", &step, 1);
        if rows.len() != 1 || rows[0]["round"] != key.round || rows[0]["result"] != result {
            return Err(GatewayError("Invalid repair check receipt.".into()).into());
        }
        let seq = rows[0]["seq"]
            .as_u64()
            .filter(|seq| *seq > 0)
            .ok_or_else(|| GatewayError("Invalid repair check sequence.".into()))?;
        Ok(RrCheckpoint {
            step,
            attempt: 1,
            done: RrReceiptId {
                seq,
                digest: sha256_hex(result.to_string()),
            },
            result,
        })
    }

    fn next_fix(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        used: u32,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<RrFixed> {
        match self.decide(episode, failed, used, history)? {
            RrFixAction::Apply {
                allowance,
                direction,
                recorded,
            } => {
                self.allowance = allowance;
                let tree = failed.result["tree"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Missing repair tree.".into()))?;
                let outcome = if recorded {
                    RrWriterOutcome::RecordedApply
                } else {
                    let failures = self.run.check_fix_history(history, direction.as_deref())?;
                    self.run
                        .rr_writer_turn(
                            RrWriterSource::Fix {
                                episode,
                                number: used + 1,
                                failed_tree: tree,
                                failed: &failed.done,
                            },
                            FIX,
                            vec![("failures", failures)],
                            vec![],
                        )
                        .map_err(|_| RrCheckError::Stopped)?
                };
                let fixed = self
                    .run
                    .rr_apply_fix(episode, used + 1, tree, &failed.done, &outcome)
                    .map_err(|_| RrCheckError::Stopped)?;
                self.last_fix = Some(fixed.done.clone());
                Ok(RrFixed {
                    tree: fixed.tree,
                    done: fixed.done,
                })
            }
            RrFixAction::Stop(stop) => {
                self.stop(episode, failed, used, history, stop)?;
                Err(RrCheckError::Stopped)
            }
            RrFixAction::MeasureProgress => {
                Err(GatewayError("Missing repair comparison.".into()).into())
            }
        }
    }

    fn exhausted(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<()> {
        match self.decide(episode, failed, 3, history)? {
            RrFixAction::Stop(stop) => self.stop(episode, failed, 3, history, stop),
            _ => Err(GatewayError("Invalid repair cap decision.".into()).into()),
        }
    }
}

impl Run {
    pub(in super::super) fn rr_checked(&mut self, applied: &RrApplied) -> Step<RrChecked> {
        let allowance = RrFixAllowance::new(self.args.fixes);
        let mut port = RunEpisode {
            run: self,
            allowance,
            last_fix: None,
            step: String::new(),
        };
        match rr_checked_effect(applied, &mut port) {
            Ok(checked) => Ok(checked),
            Err(RrCheckError::Stopped) => {
                port.run.keep_claim = true;
                Err(Halt)
            }
            Err(RrCheckError::Evidence(error)) => {
                port.run.keep_claim = true;
                port.run.rr_writer_evidence(&port.step, Err(error))
            }
        }
    }
}
