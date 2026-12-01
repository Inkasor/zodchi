use std::collections::HashSet;

pub fn select_automatic_context<'a>(
    explicit: &[(&str, usize)],
    changed: &[(&'a str, usize)],
    limit: usize,
) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut remaining = limit;
    let explicit_paths: HashSet<&str> = explicit.iter().map(|(path, _)| *path).collect();
    for (_, bytes) in explicit {
        remaining = remaining.saturating_sub(*bytes);
    }
    let mut seen = HashSet::new();
    let mut candidates: Vec<_> = changed
        .iter()
        .copied()
        .filter(|(path, _)| !explicit_paths.contains(path) && seen.insert(*path))
        .collect();
    candidates.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
    let (mut selected, mut omitted) = (Vec::new(), Vec::new());
    for (path, bytes) in candidates {
        if bytes <= remaining {
            remaining -= bytes;
            selected.push(path);
        } else {
            omitted.push(path);
        }
    }
    (selected, omitted)
}
