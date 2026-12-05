use super::*;
use std::ffi::OsString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::checks) struct CheckCpuBudget {
    pub(super) percent: u32,
    pub(super) jobs: u32,
}

pub(in crate::checks) fn check_cpu_budget(paths: &ProjectPaths) -> Result<Option<CheckCpuBudget>> {
    let home = paths.check_root().parent().expect("workspace home");
    let slug = paths
        .parent
        .file_name()
        .and_then(|name| name.to_str())
        .expect("repository slug");
    load_cpu_budget(home, slug)
}

pub(super) fn load_cpu_budget(home: &Path, repo_slug: &str) -> Result<Option<CheckCpuBudget>> {
    let global = read_cpu_budget(&home.join("check-cpu-budget.json"))?;
    let repo = read_cpu_budget(
        &home
            .join("check-cpu-budgets")
            .join(format!("{repo_slug}.json")),
    )?;
    Ok(match (global, repo) {
        (Some(a), Some(b)) => Some(CheckCpuBudget {
            percent: a.percent.min(b.percent),
            jobs: a.jobs.min(b.jobs),
        }),
        (Some(budget), None) | (None, Some(budget)) => Some(budget),
        (None, None) => None,
    })
}

fn read_cpu_budget(path: &Path) -> Result<Option<CheckCpuBudget>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return fail(format!("Cannot read check CPU budget {}.", path.display())),
    };
    let parsed = parse_cpu_budget(&data);
    match parsed.filter(|b| (1..=100).contains(&b.percent) && (1..=256).contains(&b.jobs)) {
        Some(budget) => Ok(Some(budget)),
        None => fail(format!("Invalid check CPU budget {}: expected only integer percent (1..=100) and jobs (1..=256).", path.display())),
    }
}

fn parse_cpu_budget(data: &[u8]) -> Option<CheckCpuBudget> {
    fn whitespace(data: &[u8], pos: &mut usize) {
        while data
            .get(*pos)
            .is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'))
        {
            *pos += 1;
        }
    }
    fn value(data: &[u8], pos: &mut usize) -> Option<Value> {
        whitespace(data, pos);
        let mut stream = serde_json::Deserializer::from_slice(&data[*pos..]).into_iter::<Value>();
        let value = stream.next()?.ok()?;
        *pos += stream.byte_offset();
        Some(value)
    }
    let mut pos = 0;
    whitespace(data, &mut pos);
    if data.get(pos) != Some(&b'{') {
        return None;
    }
    pos += 1;
    let mut percent = None;
    let mut jobs = None;
    for index in 0..2 {
        if index > 0 {
            whitespace(data, &mut pos);
            if data.get(pos) != Some(&b',') {
                return None;
            }
            pos += 1;
        }
        let name = value(data, &mut pos)?;
        whitespace(data, &mut pos);
        if data.get(pos) != Some(&b':') {
            return None;
        }
        pos += 1;
        let number = u32::try_from(value(data, &mut pos)?.as_u64()?).ok()?;
        match name.as_str()? {
            "percent" if percent.is_none() => percent = Some(number),
            "jobs" if jobs.is_none() => jobs = Some(number),
            _ => return None,
        }
    }
    whitespace(data, &mut pos);
    if data.get(pos) != Some(&b'}') {
        return None;
    }
    pos += 1;
    whitespace(data, &mut pos);
    if pos != data.len() {
        return None;
    }
    Some(CheckCpuBudget {
        percent: percent?,
        jobs: jobs?,
    })
}
pub(super) fn budgeted_extra(
    extra: Option<&BTreeMap<String, String>>,
    budget: CheckCpuBudget,
    mut inherited: impl FnMut(&str) -> Option<OsString>,
) -> BTreeMap<String, String> {
    let mut result = extra.cloned().unwrap_or_default();
    for key in ["CARGO_BUILD_JOBS", "RUST_TEST_THREADS", "RAYON_NUM_THREADS"] {
        if cfg!(windows)
            && result
                .keys()
                .any(|name| name != key && name.eq_ignore_ascii_case(key))
        {
            continue;
        }
        let inherited_value = inherited(key);
        let candidates = [
            result.get(key).map(std::ffi::OsStr::new),
            inherited_value.as_deref(),
        ];
        let mut limit = budget.jobs;
        let mut opaque = false;
        for value in candidates.into_iter().flatten() {
            let parsed = value
                .to_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|n| *n > 0);
            if let Some(value) = parsed {
                limit = limit.min(value);
            } else {
                opaque = true;
                break;
            }
        }
        if !opaque {
            result.insert(key.into(), limit.to_string());
        }
    }
    result
}

pub(super) fn cpu_control_note(
    budget: Option<CheckCpuBudget>,
    set_rate: impl FnOnce(u32) -> Option<std::io::Result<()>>,
) -> String {
    let Some(budget) = budget else {
        return String::new();
    };
    let status = match set_rate(budget.percent * 100) {
        Some(Ok(())) => "Windows job hard cap configured",
        Some(Err(_)) => "Windows job hard cap not applied",
        None => "no native hard cap on this platform",
    };
    format!(
        "Check CPU budget: requested {}%; {status}; tool jobs hint {}.",
        budget.percent, budget.jobs
    )
}
