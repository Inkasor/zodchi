use super::*;

impl Run {
    pub(super) fn acquire_writer_setup_slot(
        &mut self,
        step: &str,
        attempt: u32,
    ) -> Result<checks::CheckSlot> {
        let lane = self.verify_plan.requires_legacy_check_paths().then_some(1);
        checks::CheckSlot::acquire_production_for(
            &self.cfg.home,
            &mut self.journal,
            step,
            attempt,
            &self.check_paths,
            lane,
        )
    }
}
