use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use mithaq_ir::text_ir::{print_text_batch, TextIrBatchEncoder};
use mithaq_ir::wire::{BatchItem, BatchResponse, CostDefaults};
use mithaq_ir::{AggregateOp, ArenaOffer, CmpOp, Deed, Design, FoldOther, GroupFold, LockBinding, LockFormOffer, PickInto, Pred, RecordBound, Val, Write};

fn sample_batch() -> Vec<BatchItem> {
    let mut d1 = Design::empty(0, 0);
    d1.deeds = vec![Deed::new(0, 0)];

    let mut d2 = d1.clone();
    d2.deeds[0].permission = 1;

    let offers = vec![ArenaOffer {
        arena: 0,
        name: "Records".to_string(),
        pessimistic: Vec::new(),
        optimistic: Vec::new(),
        structural: Vec::new(),
        schema_evolutions: Vec::new(),
        cost_defaults: CostDefaults {
            direction: 0,
            structural_invariant: 0,
            optimistic_cas: 0,
            narrow_claim: 0,
            field_claim: 0,
            shared_field_claim: 0,
            whole_kind_claim: 0,
        },
    }];

    // every construct the grammar shares with the checker for pools and store-kept bounds: a
    // record bound, a group fold, a `setOneOf` write that records its pick, and a lock form that
    // binds every writer
    let mut d3 = d1.clone();
    d3.record_bounds = vec![RecordBound { kind: 1, terms: Vec::new(), rels: Vec::new() }];
    d3.group_folds = vec![
        GroupFold { kind: 1, grouping: 0, fold: AggregateOp::Sum { field: 2 }, rel: CmpOp::Le, other: FoldOther::Field { kind: 0, field: 1 } },
        GroupFold { kind: 1, grouping: 0, fold: AggregateOp::Count, rel: CmpOp::Le, other: FoldOther::Const { n: 8 } },
    ];
    d3.deeds[0].writes = vec![
        Write::SetOneOf { kind: 1, among: Pred::and(Vec::new()), field: 2, change: Val::constant(1), pick_into: None },
        Write::SetOneOf { kind: 1, among: Pred::and(Vec::new()), field: 2, change: Val::constant(-1), pick_into: Some(PickInto { kind: 0, key: Val::constant(7), field: 3 }) },
    ];
    let mut offers3 = offers.clone();
    offers3[0].pessimistic = vec![LockFormOffer { form: "wholeKind".to_string(), binds: LockBinding::EveryWriter }, LockFormOffer::from("byKey")];

    vec![
        BatchItem {
            id: "gamma".to_string(),
            design: d3,
            offers: offers3,
        },
        BatchItem {
            id: "alpha".to_string(),
            design: d1,
            offers: offers.clone(),
        },
        BatchItem {
            id: "beta".to_string(),
            design: d2,
            offers,
        },
    ]
}

#[test]
fn vendored_text_ir_matches_spec_on_disk() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let spec_root = ["../../../spec", "../../spec"]
        .into_iter()
        .map(|rel| manifest_dir.join(rel))
        .find(|p| p.join("mithaq-ir-1.0.ebnf").exists());
    let Some(spec_root) = spec_root else {
        eprintln!("skipping vendored drift check: spec/mithaq-ir-1.0.ebnf not found above {}", manifest_dir.display());
        return;
    };
    let pairs = [
        ("schema/mithaq-ir-1.0.ebnf", "mithaq-ir-1.0.ebnf"),
        ("src/text_ir/text_ir_core.rs", "generated/text_ir_core.rs"),
        ("src/text_ir/text_ir_gen.rs", "generated/text_ir_gen.rs"),
    ];
    for (vendored_rel, spec_rel) in pairs {
        let v = std::fs::read(manifest_dir.join(vendored_rel))
            .unwrap_or_else(|e| panic!("read {vendored_rel}: {e}"));
        let s = std::fs::read(spec_root.join(spec_rel))
            .unwrap_or_else(|e| panic!("read {spec_rel}: {e}"));
        assert_eq!(v, s, "vendored {vendored_rel} drifted from {}", spec_root.join(spec_rel).display());
    }
}

#[test]
fn text_ir_batch_encoder_matches_print_text_batch() {
    let items = sample_batch();
    for flat in [false, true] {
        let mut enc = TextIrBatchEncoder::new();
        assert!(enc.is_empty());
        for item in &items {
            enc.push(item);
        }
        assert_eq!(enc.len(), items.len());
        let streamed = enc.finish(flat);
        let whole = print_text_batch(&items, flat);
        assert_eq!(streamed, whole, "encoder mismatch for flat={flat}");
    }
}

#[test]
fn the_checker_accepts_and_matches_rust_text_ir() {
    // the checker built by `lake build` in this repository, or the one `MITHAQ_CHECK` names
    let bin = std::env::var_os("MITHAQ_CHECK")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lean/.lake/build/bin/mithaq-check"));
    let bin = bin.as_path();
    if !bin.exists() {
        eprintln!("skipping live mithaq-check test: {} not found", bin.display());
        return;
    }
    let items = sample_batch();
    let rust_text = print_text_batch(&items, false);

    // 1. `mithaq-check batch --all`
    let mut child = Command::new(bin)
        .args(["batch", "--all"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mithaq-check batch --all");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(rust_text.as_bytes())
        .expect("write text IR to mithaq-check");
    let out = child.wait_with_output().expect("wait mithaq-check batch --all");
    assert!(
        out.status.success(),
        "mithaq-check batch --all failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let resps: Vec<BatchResponse> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).expect("parse BatchResponse JSON"))
        .collect();
    assert_eq!(resps.len(), items.len(), "expected {} BatchResponse lines", items.len());

    // 2. `mithaq-check text-ir` byte-identity
    let mut child2 = Command::new(bin)
        .arg("text-ir")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mithaq-check text-ir");
    child2
        .stdin
        .take()
        .unwrap()
        .write_all(rust_text.as_bytes())
        .expect("write text IR to mithaq-check text-ir");
    let out2 = child2.wait_with_output().expect("wait mithaq-check text-ir");
    assert!(
        out2.status.success(),
        "mithaq-check text-ir failed ({}): {}",
        out2.status,
        String::from_utf8_lossy(&out2.stderr)
    );
    let lean_text = String::from_utf8(out2.stdout).expect("utf8 text-ir stdout");
    assert_eq!(lean_text, rust_text, "mithaq-check text-ir output differs from Rust");
}
