use super::{expand_environment, GatewayError, Plan, Result};
use std::collections::BTreeMap;
use std::path::Path;

impl Plan {
    #[doc(hidden)]
    pub fn requires_legacy_check_paths(&self) -> bool {
        self.check_env_template.is_none()
    }

    pub(crate) fn bind_check_environment(
        &self,
        cache: &Path,
        legacy_storage: bool,
    ) -> Result<BTreeMap<String, String>> {
        if let Some(template) = &self.check_env_template {
            let mut env = template.clone();
            expand_check_environment(&mut env, cache)?;
            Ok(env)
        } else if legacy_storage {
            Ok(self.project.env.clone())
        } else {
            Err(GatewayError(
                "The pin requires legacy check storage.".into(),
            ))
        }
    }

    pub(crate) fn bind_setup_environment(
        &self,
        cache: &Path,
        legacy_storage: bool,
    ) -> Result<BTreeMap<String, String>> {
        Ok(self.merge_setup_environment(self.bind_check_environment(cache, legacy_storage)?))
    }

    pub(super) fn merge_setup_environment(
        &self,
        mut env: BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        for (name, value) in &self.writer.env {
            if cfg!(windows) {
                env.retain(|existing, _| !existing.eq_ignore_ascii_case(name));
            }
            env.insert(name.clone(), value.clone());
        }
        env
    }
}

pub(super) fn expand_check_environment(
    env: &mut BTreeMap<String, String>,
    cache: &Path,
) -> Result<()> {
    expand_environment(env, "env", "{cache}", &cache.to_string_lossy())
}
