use super::{expert_pick, round_limit_options, Result, Run};
use serde_json::{json, Value};
use zodchi_flow_engine::journal::read_project_level;

impl Run {
    pub(super) fn render_round_limit_question(
        &self,
        review: &Value,
        used: bool,
        prior: Option<&Value>,
        open: &[Value],
    ) -> Result<(Value, String, String)> {
        let run = self.journal.read_value("run.json").unwrap_or(Value::Null);
        let level = read_project_level(&run)?;
        let (model, model_note) = if used {
            (Value::Null, "The expert round was used.".to_string())
        } else if let Some(waiting) = prior {
            (
                waiting["expertModel"].clone(),
                waiting["modelNote"].as_str().unwrap_or("").to_string(),
            )
        } else {
            match expert_pick(&self.cfg, &run, None) {
                Ok(pick) => (pick.to_json(), format!("Proposed expert: hardWriter {} {} {}.", pick.provider, pick.model, pick.effort)),
                Err(why) => (Value::Null, format!("No proposed hardWriter model is available: {why}. Specify model in the answer.")),
            }
        };
        let mut choices = String::new();
        for option in round_limit_options(used, self.args.isolated) {
            choices.push_str(option);
            choices.push_str(if option == "accept" { " or " } else { ", " });
        }
        choices.push_str("the close command");
        let mut question = if used {
            let raw = self
                .journal
                .read_value(&format!("reviews/review-{}.json", self.review_number))
                .unwrap_or(Value::Null);
            format!("After {} ordinary rounds, {model_note} Expert review verdict: {}. Summary: {}. Not verified: {}. Open important findings and history: {}. Choose {choices}.", self.args.rounds, review["verdict"].as_str().unwrap_or(""), review["summary"].as_str().unwrap_or(""), raw["notVerified"], json!(open))
        } else {
            format!("After {} review rounds, open important findings and history: {}. {model_note} Choose {choices}.", self.args.rounds, json!(open))
        };
        if let Some(level) = level {
            question.push_str(&format!(
                " The project level for this review is {}.",
                level.as_str()
            ));
        }
        Ok((model, model_note, question))
    }
}
