use std::collections::{BTreeMap, BTreeSet};
use zodchi_flow_engine::{
    claims,
    patch::{self, Patch},
};

pub(crate) enum ReviewVerdict {
    Approved,
    ChangesRequested,
    Blocked,
}

pub(crate) enum SizeVerdict {
    Fits,
    TooLarge,
}

pub(crate) struct FileFindings {
    pub(crate) path: String,
    pub(crate) must_fix_ids: Vec<String>,
}

pub(crate) enum RepairOffer<'a> {
    NotSupplied,
    CannotSupply,
    Proposed {
        patch: &'a Patch,
        file_findings: &'a [FileFindings],
    },
}

pub(crate) enum PathFact {
    Absent,
    Regular { blob: String, is_text: bool },
    LinkOrReparse,
    NotRegular,
    Uncertain,
}

pub(crate) struct Admission<'a> {
    pub(crate) verdict: ReviewVerdict,
    pub(crate) open_evidence_gap: bool,
    pub(crate) screening_passed: bool,
    pub(crate) must_fix_ids: &'a [String],
    pub(crate) offer: RepairOffer<'a>,
    pub(crate) repo_norm: &'a str,
    pub(crate) claimed: &'a BTreeMap<String, bool>,
    pub(crate) facts: &'a BTreeMap<String, PathFact>,
    pub(crate) size: SizeVerdict,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    NoRepairNeeded,
    Admit(RepairPlan),
    WriterFallback(FallbackReason),
    Block(BlockReason),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BlockReason {
    ScreeningBlocked,
    OpenEvidenceGap,
    ReviewBlocked,
    ContradictoryApproval,
    NoMustFix,
    PatchNotDone,
    AmbiguousClaims,
    UnsafePath,
    MissingPathFact,
    StalePreimage,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FallbackReason {
    SizeLimit,
    NoProposal,
    CannotSupply,
    EmptyPatch,
    NoncanonicalPath,
    OutsideClaim,
    DuplicatePath,
    OverlappingPaths,
    ClaimSpelling,
    ClaimCaseCollision,
    ProtectedPath,
    UnsupportedChange,
    NonTextPreimage,
    ExtraMapping,
    DuplicateMapping,
    MissingFileIds,
    UnknownMustFixId,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RepairPlan {
    pub(crate) summary: String,
    pub(crate) writes: Vec<PlannedWrite>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PlannedWrite {
    pub(crate) path: String,
    pub(crate) before: Option<String>,
    pub(crate) content: Vec<u8>,
    pub(crate) must_fix_ids: Vec<String>,
}

fn canonical(path: &str) -> bool {
    patch::plain(path) && claims::norm(path).is_ok_and(|normalized| normalized == path)
}

pub(in crate::code_package) fn has_claim_case_collision(claimed: &BTreeMap<String, bool>) -> bool {
    let mut spellings = BTreeMap::new();
    for path in claimed.keys() {
        for spelling in path
            .match_indices('/')
            .map(|(index, _)| &path[..index])
            .chain(std::iter::once(path.as_str()))
        {
            if spellings
                .insert(spelling.to_lowercase(), spelling)
                .is_some_and(|previous| previous != spelling)
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn decide(input: Admission<'_>) -> Decision {
    use BlockReason as B;
    use Decision::{Block, WriterFallback as Fallback};
    use FallbackReason as F;

    if !input.screening_passed {
        return Block(B::ScreeningBlocked);
    }
    if input.open_evidence_gap {
        return Block(B::OpenEvidenceGap);
    }
    match input.verdict {
        ReviewVerdict::Blocked => return Block(B::ReviewBlocked),
        ReviewVerdict::Approved => {
            return if input.must_fix_ids.is_empty()
                && matches!(input.offer, RepairOffer::NotSupplied)
            {
                Decision::NoRepairNeeded
            } else {
                Block(B::ContradictoryApproval)
            };
        }
        ReviewVerdict::ChangesRequested if input.must_fix_ids.is_empty() => {
            return Block(B::NoMustFix);
        }
        ReviewVerdict::ChangesRequested => {}
    }

    if let RepairOffer::Proposed { patch, .. } = &input.offer {
        if patch.status != "done" {
            return Block(B::PatchNotDone);
        }
        let mut identities = BTreeSet::new();
        if input
            .claimed
            .keys()
            .any(|path| !identities.insert(claims::fold(input.repo_norm, path)))
        {
            return Block(B::AmbiguousClaims);
        }
        let mut unsafe_path = false;
        let mut missing = false;
        let mut stale = false;
        for change in &patch.changes {
            if !canonical(&change.path) || !input.claimed.contains_key(&change.path) {
                continue;
            }
            match input.facts.get(&change.path) {
                None => missing = true,
                Some(PathFact::LinkOrReparse | PathFact::NotRegular | PathFact::Uncertain) => {
                    unsafe_path = true;
                }
                Some(PathFact::Absent) => {
                    if change.op == "modify" && change.base_blob.is_some() {
                        stale = true;
                    }
                }
                Some(PathFact::Regular { blob, .. }) => {
                    if (change.op == "create" && change.base_blob.is_none())
                        || (change.op == "modify"
                            && change.base_blob.as_ref().is_some_and(|base| base != blob))
                    {
                        stale = true;
                    }
                }
            }
        }
        if unsafe_path {
            return Block(B::UnsafePath);
        }
        if missing {
            return Block(B::MissingPathFact);
        }
        if stale {
            return Block(B::StalePreimage);
        }
    }

    if matches!(input.size, SizeVerdict::TooLarge) {
        return Fallback(F::SizeLimit);
    }
    let (patch, rows) = match input.offer {
        RepairOffer::NotSupplied => return Fallback(F::NoProposal),
        RepairOffer::CannotSupply => return Fallback(F::CannotSupply),
        RepairOffer::Proposed {
            patch,
            file_findings,
        } => (patch, file_findings),
    };
    if patch.changes.is_empty() {
        return Fallback(F::EmptyPatch);
    }
    if patch.changes.iter().any(|c| !canonical(&c.path)) {
        return Fallback(F::NoncanonicalPath);
    }
    let folded_claims: BTreeMap<_, _> = input
        .claimed
        .iter()
        .map(|(path, protected)| (claims::fold(input.repo_norm, path), (path, protected)))
        .collect();
    let paths: Vec<_> = patch
        .changes
        .iter()
        .map(|c| claims::fold(input.repo_norm, &c.path))
        .collect();
    if paths.iter().any(|path| !folded_claims.contains_key(path)) {
        return Fallback(F::OutsideClaim);
    }
    if paths.iter().collect::<BTreeSet<_>>().len() != paths.len() {
        return Fallback(F::DuplicatePath);
    }
    for (i, a) in paths.iter().enumerate() {
        for b in &paths[i + 1..] {
            if a.strip_prefix(b.as_str())
                .is_some_and(|s| s.starts_with('/'))
                || b.strip_prefix(a.as_str())
                    .is_some_and(|s| s.starts_with('/'))
            {
                return Fallback(F::OverlappingPaths);
            }
        }
    }
    if patch
        .changes
        .iter()
        .zip(&paths)
        .any(|(c, key)| folded_claims[key].0 != &c.path)
    {
        return Fallback(F::ClaimSpelling);
    }
    if patch.changes.iter().any(|c| input.claimed[&c.path]) {
        return Fallback(F::ProtectedPath);
    }
    if patch.changes.iter().any(|c| {
        !((c.op == "create" && c.base_blob.is_none())
            || (c.op == "modify" && c.base_blob.is_some()))
            || c.from.is_some()
            || c.edits.is_some()
            || c.content
                .as_ref()
                .is_none_or(|bytes| bytes.contains(&0) || std::str::from_utf8(bytes).is_err())
    }) {
        return Fallback(F::UnsupportedChange);
    }
    if patch.changes.iter().any(|c| {
        c.op == "modify"
            && matches!(
                input.facts.get(&c.path),
                Some(PathFact::Regular { is_text: false, .. })
            )
    }) {
        return Fallback(F::NonTextPreimage);
    }
    if rows
        .iter()
        .any(|row| !patch.changes.iter().any(|c| c.path == row.path))
    {
        return Fallback(F::ExtraMapping);
    }
    let mut mapped = BTreeSet::new();
    if rows.iter().any(|row| !mapped.insert(&row.path)) {
        return Fallback(F::DuplicateMapping);
    }
    if patch.changes.iter().any(|c| {
        !rows
            .iter()
            .any(|row| row.path == c.path && !row.must_fix_ids.is_empty())
    }) {
        return Fallback(F::MissingFileIds);
    }
    if rows
        .iter()
        .flat_map(|row| &row.must_fix_ids)
        .any(|id| !input.must_fix_ids.contains(id))
    {
        return Fallback(F::UnknownMustFixId);
    }
    if has_claim_case_collision(input.claimed) {
        return Fallback(F::ClaimCaseCollision);
    }
    Decision::Admit(RepairPlan {
        summary: patch.summary.clone(),
        writes: patch
            .changes
            .iter()
            .map(|c| PlannedWrite {
                path: c.path.clone(),
                before: c.base_blob.clone(),
                content: c.content.clone().expect("validated content"),
                must_fix_ids: rows
                    .iter()
                    .find(|row| row.path == c.path)
                    .expect("validated mapping")
                    .must_fix_ids
                    .clone(),
            })
            .collect(),
    })
}
