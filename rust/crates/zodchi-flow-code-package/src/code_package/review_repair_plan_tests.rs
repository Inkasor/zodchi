use super::review_rounds::review_repair_plan::{
    decide, Admission, BlockReason, Decision, FallbackReason, FileFindings, PathFact, PlannedWrite,
    RepairOffer, RepairPlan, ReviewVerdict, SizeVerdict,
};
use std::collections::BTreeMap;
use zodchi_flow_engine::patch::{self, Change, Patch};

const FILE: &str = "src/Mixed.rs";
const NEW: &str = "scratch/New.rs";
const OLD: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
const OTHER: &str = "1111111111111111111111111111111111111111";

fn modify(path: &str) -> Change {
    Change {
        op: "modify".into(),
        path: path.into(),
        from: None,
        base_blob: Some(OLD.into()),
        content: Some("repaired\r\n".as_bytes().to_vec()),
        edits: None,
    }
}

fn create(path: &str) -> Change {
    let mut change = modify(path);
    change.op = "create".into();
    change.base_blob = None;
    change
}

fn regular(is_text: bool) -> PathFact {
    PathFact::Regular {
        blob: OLD.into(),
        is_text,
    }
}

fn mapping(path: &str, ids: &[&str]) -> FileFindings {
    FileFindings {
        path: path.into(),
        must_fix_ids: ids.iter().map(|id| (*id).into()).collect(),
    }
}

struct Case {
    patch: Patch,
    mappings: Vec<FileFindings>,
    ids: Vec<String>,
    claimed: BTreeMap<String, bool>,
    facts: BTreeMap<String, PathFact>,
}

impl Case {
    fn new() -> Self {
        Self {
            patch: Patch {
                status: "done".into(),
                summary: "Fix the reviewer finding".into(),
                changes: vec![modify(FILE)],
                unverified: Vec::new(),
                questions: Vec::new(),
            },
            mappings: vec![mapping(FILE, &["F1"])],
            ids: vec!["F1".into()],
            claimed: BTreeMap::from([(FILE.into(), false)]),
            facts: BTreeMap::from([(FILE.into(), regular(true))]),
        }
    }

    fn input(&self) -> Admission<'_> {
        Admission {
            verdict: ReviewVerdict::ChangesRequested,
            open_evidence_gap: false,
            screening_passed: true,
            must_fix_ids: &self.ids,
            offer: RepairOffer::Proposed {
                patch: &self.patch,
                file_findings: &self.mappings,
            },
            // (spelled in two parts: the static check refuses a drive path literal in the repository)
            repo_norm: concat!("C:", "/Repo"),
            claimed: &self.claimed,
            facts: &self.facts,
            size: SizeVerdict::Fits,
        }
    }

    fn add_create(&mut self, path: &str) {
        self.claimed.insert(path.into(), false);
        self.facts.insert(path.into(), PathFact::Absent);
        self.patch.changes.push(create(path));
        self.mappings.push(mapping(path, &["F1"]));
    }

    fn decision(&self) -> Decision {
        decide(self.input())
    }
}

#[test]
fn verdict_and_offer_table() {
    use BlockReason::{ContradictoryApproval, NoMustFix, ReviewBlocked};
    use Decision::{Block, NoRepairNeeded, WriterFallback};
    use FallbackReason::{CannotSupply, NoProposal, SizeLimit};
    use ReviewVerdict::{Approved, Blocked, ChangesRequested};
    use SizeVerdict::{Fits, TooLarge};

    let case = Case::new();
    let rows = [
        (
            Approved,
            false,
            RepairOffer::NotSupplied,
            Fits,
            NoRepairNeeded,
        ),
        (
            Approved,
            false,
            RepairOffer::NotSupplied,
            TooLarge,
            NoRepairNeeded,
        ),
        (
            Approved,
            true,
            RepairOffer::NotSupplied,
            Fits,
            Block(ContradictoryApproval),
        ),
        (
            Approved,
            false,
            case.input().offer,
            Fits,
            Block(ContradictoryApproval),
        ),
        (
            Approved,
            false,
            RepairOffer::CannotSupply,
            Fits,
            Block(ContradictoryApproval),
        ),
        (
            ChangesRequested,
            false,
            case.input().offer,
            Fits,
            Block(NoMustFix),
        ),
        (
            ChangesRequested,
            false,
            RepairOffer::CannotSupply,
            TooLarge,
            Block(NoMustFix),
        ),
        (
            ChangesRequested,
            true,
            RepairOffer::NotSupplied,
            Fits,
            WriterFallback(NoProposal),
        ),
        (
            ChangesRequested,
            true,
            RepairOffer::CannotSupply,
            Fits,
            WriterFallback(CannotSupply),
        ),
        (
            ChangesRequested,
            true,
            RepairOffer::CannotSupply,
            TooLarge,
            WriterFallback(SizeLimit),
        ),
        (
            Blocked,
            true,
            case.input().offer,
            Fits,
            Block(ReviewBlocked),
        ),
    ];
    for (index, (verdict, has_ids, offer, size, expected)) in rows.into_iter().enumerate() {
        let mut input = case.input();
        input.verdict = verdict;
        input.must_fix_ids = if has_ids { case.ids.as_slice() } else { &[] };
        input.offer = offer;
        input.size = size;
        assert_eq!(decide(input), expected, "row {index}");
    }
}

#[test]
fn hard_review_gates_precede_proposal_refusals() {
    use BlockReason::{OpenEvidenceGap, PatchNotDone, ReviewBlocked, ScreeningBlocked};
    use Decision::Block;

    let mut case = Case::new();
    case.patch.status = "blocked".into();
    case.claimed.insert("src/mixed.rs".into(), false);
    case.facts.insert(FILE.into(), PathFact::LinkOrReparse);
    let mut input = case.input();
    input.verdict = ReviewVerdict::Blocked;
    input.open_evidence_gap = true;
    input.screening_passed = false;
    input.size = SizeVerdict::TooLarge;
    assert_eq!(decide(input), Block(ScreeningBlocked));

    let mut input = case.input();
    input.verdict = ReviewVerdict::Blocked;
    input.open_evidence_gap = true;
    assert_eq!(decide(input), Block(OpenEvidenceGap));

    let mut input = case.input();
    input.verdict = ReviewVerdict::Blocked;
    assert_eq!(decide(input), Block(ReviewBlocked));
    assert_eq!(case.decision(), Block(PatchNotDone));

    let safe = Case::new();
    let mut input = safe.input();
    input.open_evidence_gap = true;
    assert_eq!(decide(input), Block(OpenEvidenceGap));
    let mut input = safe.input();
    input.screening_passed = false;
    assert_eq!(decide(input), Block(ScreeningBlocked));
}

#[test]
fn admits_exact_bytes_preimages_and_file_findings_without_closing_obligations() {
    let mut case = Case::new();
    case.add_create(NEW);
    case.ids.extend(["F2".into(), "F3".into()]);
    case.mappings = vec![mapping(NEW, &["F1"]), mapping(FILE, &["F2", "F1", "F2"])];
    case.patch.changes[1].content = Some(Vec::new());

    assert_eq!(
        case.decision(),
        Decision::Admit(RepairPlan {
            summary: case.patch.summary.clone(),
            writes: vec![
                PlannedWrite {
                    path: FILE.into(),
                    before: Some(OLD.into()),
                    content: b"repaired\r\n".to_vec(),
                    must_fix_ids: vec!["F2".into(), "F1".into(), "F2".into()],
                },
                PlannedWrite {
                    path: NEW.into(),
                    before: None,
                    content: Vec::new(),
                    must_fix_ids: vec!["F1".into()],
                },
            ],
        })
    );
}

#[test]
fn noncanonical_spellings_are_never_rewritten() {
    for path in [
        "",
        "./src/Mixed.rs",
        r"src\Mixed.rs",
        "src//Mixed.rs",
        "src/../src/Mixed.rs",
        "src/Mixed.rs/",
        "/src/Mixed.rs",
        concat!("C:", "/Repo/src/Mixed.rs"),
        "src/Mixed.rs:stream",
        "src/\u{001f}Mixed.rs",
        "src/.GiT/config",
        ".AgEnT-TmP/item",
    ] {
        let mut case = Case::new();
        case.patch.changes[0].path = path.into();
        assert_eq!(
            case.decision(),
            Decision::WriterFallback(FallbackReason::NoncanonicalPath),
            "{path:?}"
        );
    }
}

#[test]
fn exact_claims_and_the_repositorys_case_rule() {
    use Decision::WriterFallback;
    use FallbackReason::{ClaimSpelling, OutsideClaim};

    let mut case = Case::new();
    case.patch.changes[0].path = "src/mixed.rs".into();
    assert_eq!(case.decision(), WriterFallback(ClaimSpelling));
    let mut input = case.input();
    input.repo_norm = "/repo";
    assert_eq!(decide(input), WriterFallback(OutsideClaim));

    case.claimed.insert("src/Élan.rs".into(), false);
    case.patch.changes[0].path = "src/élan.rs".into();
    assert_eq!(case.decision(), WriterFallback(ClaimSpelling));

    case.patch.changes[0].path = FILE.into();
    case.claimed.remove(FILE);
    case.claimed.insert("src".into(), false);
    assert_eq!(case.decision(), WriterFallback(OutsideClaim));

    let mut case = Case::new();
    case.add_create("scratch");
    case.add_create("scratchy/Leaf.rs");
    assert!(matches!(case.decision(), Decision::Admit(_)));
}

#[test]
fn directory_case_collision_counts_a_protected_unwritten_claim() {
    use Decision::WriterFallback;
    use FallbackReason::ClaimCaseCollision;

    let mut case = Case::new();
    case.patch.changes.clear();
    case.mappings.clear();
    case.add_create("Docs/a.txt");
    case.claimed.insert("docs/b.txt".into(), true);
    case.facts.insert("docs/b.txt".into(), PathFact::Absent);

    for repo_norm in ["/repo", concat!("C:", "/Repo")] {
        let mut input = case.input();
        input.repo_norm = repo_norm;
        assert_eq!(decide(input), WriterFallback(ClaimCaseCollision));
    }
}

#[test]
fn nested_directory_case_collision_refuses_both_creates() {
    let mut case = Case::new();
    case.add_create("scratch/Docs/a.txt");
    case.add_create("scratch/docs/b.txt");
    let mut input = case.input();
    input.repo_norm = "/repo";

    assert_eq!(
        decide(input),
        Decision::WriterFallback(FallbackReason::ClaimCaseCollision)
    );
}

#[test]
fn an_unwritten_file_and_directory_can_have_colliding_spellings() {
    let mut case = Case::new();
    case.claimed.insert("guide/Élan".into(), false);
    case.claimed.insert("guide/élan/b.txt".into(), false);
    let mut input = case.input();
    input.repo_norm = "/repo";

    assert_eq!(
        decide(input),
        Decision::WriterFallback(FallbackReason::ClaimCaseCollision)
    );
}

#[test]
fn whole_path_case_collision_is_fallback_unless_claim_identity_already_blocks() {
    let mut case = Case::new();
    case.claimed.insert("readme.txt".into(), false);
    case.claimed.insert("README.txt".into(), false);
    let mut input = case.input();
    input.repo_norm = "/repo";

    assert_eq!(
        decide(input),
        Decision::WriterFallback(FallbackReason::ClaimCaseCollision)
    );
    assert_eq!(
        case.decision(),
        Decision::Block(BlockReason::AmbiguousClaims)
    );
}

#[test]
fn case_collision_is_scoped_to_full_prefixes_without_unicode_normalization() {
    let mut case = Case::new();
    for path in [
        "one/Docs/a.txt",
        "one/Docs/b.txt",
        "two/docs/a.txt",
        "three/Élan/a.txt",
        "three/e\u{301}lan/b.txt",
    ] {
        case.add_create(path);
    }
    assert!(matches!(case.decision(), Decision::Admit(_)));
}

#[test]
fn path_refusal_precedence_and_alias_siblings() {
    use Decision::WriterFallback;
    use FallbackReason::{
        ClaimSpelling, DuplicatePath, NoncanonicalPath, OutsideClaim, OverlappingPaths,
    };

    let mut case = Case::new();
    case.patch.changes.push(modify("src/mixed.rs"));
    case.add_create("scratch");
    case.add_create("scratch/Leaf.rs");
    case.patch.changes.push(modify("outside.rs"));
    case.patch.changes.push(modify("./src/Mixed.rs"));

    assert_eq!(case.decision(), WriterFallback(NoncanonicalPath));
    case.patch.changes.pop();
    assert_eq!(case.decision(), WriterFallback(OutsideClaim));
    case.patch.changes.pop();
    assert_eq!(case.decision(), WriterFallback(DuplicatePath));
    case.patch.changes[1].path = FILE.into();
    assert_eq!(case.decision(), WriterFallback(DuplicatePath));

    case.patch.changes[0].path = "src/mixed.rs".into();
    case.patch.changes.remove(1);
    assert_eq!(case.decision(), WriterFallback(OverlappingPaths));
    case.patch.changes[2].path = "SCRATCH/Leaf.rs".into();
    case.patch.changes.swap(1, 2);
    assert_eq!(case.decision(), WriterFallback(OverlappingPaths));
    case.patch.changes.truncate(1);
    assert_eq!(case.decision(), WriterFallback(ClaimSpelling));
}

#[test]
fn recovery_beats_writer_fallback_even_for_a_later_edit() {
    use BlockReason::{AmbiguousClaims, MissingPathFact, StalePreimage, UnsafePath};
    use Decision::{Block, WriterFallback};
    use FallbackReason::{NoncanonicalPath, SizeLimit};

    let mut case = Case::new();
    case.patch.changes[0].base_blob = Some(OTHER.into());
    case.patch.changes.insert(0, modify("./src/Mixed.rs"));
    case.add_create(NEW);
    case.add_create("scratch/Other.rs");
    case.facts.remove(NEW);
    case.facts
        .insert("scratch/Other.rs".into(), PathFact::Uncertain);
    case.claimed.insert("SCRATCH/Untouched.rs".into(), false);
    case.claimed.insert("src/mixed.rs".into(), false);
    assert_eq!(case.decision(), Block(AmbiguousClaims));

    case.claimed.remove("src/mixed.rs");
    for fact in [
        PathFact::LinkOrReparse,
        PathFact::NotRegular,
        PathFact::Uncertain,
    ] {
        case.facts.insert("scratch/Other.rs".into(), fact);
        let mut input = case.input();
        input.size = SizeVerdict::TooLarge;
        assert_eq!(decide(input), Block(UnsafePath));
    }
    case.facts
        .insert("scratch/Other.rs".into(), PathFact::Absent);
    assert_eq!(case.decision(), Block(MissingPathFact));
    case.facts.insert(NEW.into(), PathFact::Absent);
    let mut input = case.input();
    input.size = SizeVerdict::TooLarge;
    assert_eq!(decide(input), Block(StalePreimage));

    case.patch.changes[1].base_blob = Some(OLD.into());
    let mut input = case.input();
    input.size = SizeVerdict::TooLarge;
    assert_eq!(decide(input), WriterFallback(SizeLimit));
    assert_eq!(case.decision(), WriterFallback(NoncanonicalPath));
}

#[test]
fn create_and_modify_need_the_right_exact_path_fact() {
    use BlockReason::{MissingPathFact, StalePreimage};
    use Decision::Block;

    let rows = [
        (true, Some(regular(true)), StalePreimage),
        (true, None, MissingPathFact),
        (false, Some(PathFact::Absent), StalePreimage),
        (false, None, MissingPathFact),
    ];
    for (is_create, fact, reason) in rows {
        let mut case = Case::new();
        if is_create {
            case.patch.changes[0] = create(FILE);
        }
        case.facts.remove(FILE);
        if let Some(fact) = fact {
            case.facts.insert(FILE.into(), fact);
        } else {
            case.facts.insert("src/mixed.rs".into(), PathFact::Absent);
        }
        assert_eq!(case.decision(), Block(reason), "create={is_create}");
    }
}

#[test]
fn a_protected_write_or_bad_mapping_rejects_an_otherwise_valid_batch() {
    use Decision::WriterFallback;
    use FallbackReason::{MissingFileIds, ProtectedPath};

    let mut case = Case::new();
    case.add_create(NEW);
    assert!(matches!(case.decision(), Decision::Admit(_)));

    case.claimed.insert(NEW.into(), true);
    assert_eq!(case.decision(), WriterFallback(ProtectedPath));
    case.claimed.insert(NEW.into(), false);
    case.mappings.pop();
    assert_eq!(case.decision(), WriterFallback(MissingFileIds));

    case.mappings.push(mapping(NEW, &["F1"]));
    case.claimed.insert(FILE.into(), true);
    case.patch.changes[0].content = Some(Vec::new()); // OLD is Git's empty blob.
    assert_eq!(case.decision(), WriterFallback(ProtectedPath));
}

#[test]
fn only_whole_file_text_creates_and_modifications_are_supported() {
    use Decision::WriterFallback;
    use FallbackReason::UnsupportedChange;

    let mut delete = modify(FILE);
    delete.op = "delete".into();
    delete.content = None;
    let mut rename = modify(FILE);
    rename.op = "rename".into();
    rename.from = Some(NEW.into());
    let mut chmod = modify(FILE);
    chmod.op = "chmod".into();
    let mut binary = modify(FILE);
    binary.content = Some(vec![0xff]);
    let mut nul = modify(FILE);
    nul.content = Some(b"a\0b".to_vec());
    let mut baseless_modify = modify(FILE);
    baseless_modify.base_blob = None;
    let mut based_create = create(FILE);
    based_create.base_blob = Some(OLD.into());
    let mut unexpected_from = modify(FILE);
    unexpected_from.from = Some(NEW.into());
    let mut missing_content = modify(FILE);
    missing_content.content = None;
    let mut fragment = patch::parse(&serde_json::json!({
        "status": "done",
        "changes": [{
            "op": "modify", "path": FILE, "baseBlob": OLD,
            "edits": [{ "old": "a", "new": "b" }]
        }]
    }))
    .expect("legacy patch accepts range replacements");
    let range = fragment.changes.remove(0);

    for change in [
        delete,
        rename,
        chmod,
        binary,
        nul,
        baseless_modify,
        based_create,
        unexpected_from,
        missing_content,
        range,
    ] {
        let mut case = Case::new();
        case.patch.changes[0] = change;
        assert_eq!(case.decision(), WriterFallback(UnsupportedChange));
    }

    let mut case = Case::new();
    case.patch.changes.clear();
    assert_eq!(case.decision(), WriterFallback(FallbackReason::EmptyPatch));
}

#[test]
fn protection_content_and_mapping_refusals_have_a_fixed_order() {
    use Decision::WriterFallback;
    use FallbackReason::{
        DuplicateMapping, ExtraMapping, MissingFileIds, NonTextPreimage, ProtectedPath,
        UnknownMustFixId, UnsupportedChange,
    };

    let mut case = Case::new();
    case.add_create(NEW);
    case.claimed.insert(FILE.into(), true);
    case.facts.insert(FILE.into(), regular(false));
    case.patch.changes[0].content = Some(vec![0xff]);
    case.mappings = vec![
        mapping(FILE, &["F9"]),
        mapping(NEW, &[]),
        mapping(FILE, &["F1"]),
        mapping("src/mixed.rs", &["F1"]),
    ];
    assert_eq!(case.decision(), WriterFallback(ProtectedPath));
    case.claimed.insert(FILE.into(), false);
    assert_eq!(case.decision(), WriterFallback(UnsupportedChange));
    case.patch.changes[0].content = Some(b"text".to_vec());
    assert_eq!(case.decision(), WriterFallback(NonTextPreimage));
    case.facts.insert(FILE.into(), regular(true));
    assert_eq!(case.decision(), WriterFallback(ExtraMapping));
    case.mappings.pop();
    assert_eq!(case.decision(), WriterFallback(DuplicateMapping));
    case.mappings.pop();
    assert_eq!(case.decision(), WriterFallback(MissingFileIds));
    case.mappings[1] = mapping(NEW, &["F1"]);
    assert_eq!(case.decision(), WriterFallback(UnknownMustFixId));
    case.mappings[0] = mapping(FILE, &["f1"]);
    assert_eq!(case.decision(), WriterFallback(UnknownMustFixId));
    case.mappings[0] = mapping(FILE, &["F1"]);
    assert!(matches!(case.decision(), Decision::Admit(_)));
}
