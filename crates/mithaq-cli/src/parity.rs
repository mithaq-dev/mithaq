//! Reusable byte-equality `.miq` parity harness for comparing a 0.1 baseline catalog against a
//! 0.2 candidate catalog side by side.
//!
//! Each catalog is exported inside its own [`Catalog::with_registry`] scope via
//! [`crate::export`] so independent kind registrations never collide. On any mismatch,
//! [`format_line_diff`] prints a focused line-by-line diff naming the exact diverging lines.

use mithaq::inspect::Catalog;
use mithaq_planner::Deployment;

use crate::export;

/// Side-by-side export outputs and byte-equality flags for a baseline and candidate catalog.
#[derive(Debug, Clone)]
pub struct ParityReport {
    /// Baseline `whole.miq` text.
    pub baseline_whole: String,
    /// Candidate `whole.miq` text.
    pub candidate_whole: String,
    /// Baseline `controls.miq` text.
    pub baseline_controls: String,
    /// Candidate `controls.miq` text.
    pub candidate_controls: String,
    /// Whether `whole.miq` matched byte for byte.
    pub whole_equal: bool,
    /// Whether `controls.miq` matched byte for byte.
    pub controls_equal: bool,
}

/// Exports `baseline` and `candidate` side by side on `dep` and compares `whole.miq` and
/// `controls.miq` byte for byte.
pub fn compare_miq_parity(
    baseline: &Catalog,
    candidate: &Catalog,
    dep: &Deployment,
) -> Result<ParityReport, Vec<String>> {
    // each export numbers its texts and ids from a fresh batch, as a `miq` run of its own does:
    // the baseline's numbering must not leak into the candidate's
    let fresh = || mithaq_planner::export::env::seed_batch_ids(&serde_json::json!({}));
    fresh();
    let base = baseline
        .with_registry(|| export(baseline, dep))
        .map_err(|es| es.into_iter().map(|e| format!("baseline: {e}")).collect::<Vec<_>>())?;
    fresh();
    let cand = candidate
        .with_registry(|| export(candidate, dep))
        .map_err(|es| es.into_iter().map(|e| format!("candidate: {e}")).collect::<Vec<_>>())?;

    if !base.left_out.is_empty() {
        return Err(base
            .left_out
            .iter()
            .map(|e| format!("baseline left out `{}`: {}", e.deed, e.message))
            .collect());
    }
    if !cand.left_out.is_empty() {
        return Err(cand
            .left_out
            .iter()
            .map(|e| format!("candidate left out `{}`: {}", e.deed, e.message))
            .collect());
    }

    let whole_equal = base.whole.as_bytes() == cand.whole.as_bytes();
    let controls_equal = base.controls.as_bytes() == cand.controls.as_bytes();

    Ok(ParityReport {
        baseline_whole: base.whole,
        candidate_whole: cand.whole,
        baseline_controls: base.controls,
        candidate_controls: cand.controls,
        whole_equal,
        controls_equal,
    })
}

/// Formats a readable line-by-line diff between `expected` (baseline) and `actual` (candidate).
pub fn format_line_diff(label: &str, expected: &str, actual: &str) -> String {
    let exp: Vec<&str> = expected.lines().collect();
    let act: Vec<&str> = actual.lines().collect();
    let max_len = exp.len().max(act.len());

    let mut out = format!(
        "{label} mismatch: baseline has {} bytes ({} lines), candidate has {} bytes ({} lines)\n",
        expected.len(),
        exp.len(),
        actual.len(),
        act.len()
    );

    let mut shown = 0usize;
    let mut total_diffs = 0usize;
    let mut first_diff: Option<usize> = None;

    for i in 0..max_len {
        let e = exp.get(i).copied();
        let a = act.get(i).copied();
        if e != a {
            total_diffs += 1;
            if first_diff.is_none() {
                first_diff = Some(i);
                // Show up to 2 lines of preceding context before the first difference.
                let start = i.saturating_sub(2);
                for ctx in start..i {
                    if let Some(line) = exp.get(ctx) {
                        out.push_str(&format!("  {:>4} | {line}\n", ctx + 1));
                    }
                }
            }
            if shown < 40 {
                if let Some(line) = e {
                    out.push_str(&format!("- {:>4} | {line}\n", i + 1));
                }
                if let Some(line) = a {
                    out.push_str(&format!("+ {:>4} | {line}\n", i + 1));
                }
                shown += 1;
            }
        }
    }

    if total_diffs > shown {
        out.push_str(&format!("... ({} more differing lines omitted)\n", total_diffs - shown));
    }
    if total_diffs == 0 && expected.as_bytes() != actual.as_bytes() {
        out.push_str("(lines match, but trailing newline or line endings differ)\n");
    }
    out
}

/// Asserts that `baseline` and `candidate` export a **byte-for-byte identical** `whole.miq` on
/// `dep`, panicking with a clear line diff on any mismatch.
pub fn assert_miq_parity(
    baseline: &Catalog,
    candidate: &Catalog,
    dep: &Deployment,
) -> ParityReport {
    let report = compare_miq_parity(baseline, candidate, dep)
        .unwrap_or_else(|errs| panic!("miq parity export failed:\n{}", errs.join("\n")));

    if !report.whole_equal {
        panic!(
            "byte-equality .miq parity check failed:\n\n{}",
            format_line_diff("whole.miq", &report.baseline_whole, &report.candidate_whole)
        );
    }
    report
}

/// Like [`assert_miq_parity`], and also asserts byte-for-byte equality of `controls.miq`.
pub fn assert_miq_parity_with_controls(
    baseline: &Catalog,
    candidate: &Catalog,
    dep: &Deployment,
) -> ParityReport {
    let report = assert_miq_parity(baseline, candidate, dep);
    if !report.controls_equal {
        panic!(
            "byte-equality .miq parity check failed:\n\n{}",
            format_line_diff(
                "controls.miq",
                &report.baseline_controls,
                &report.candidate_controls,
            )
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_line_diff_reports_exact_mismatch_and_context() {
        let base = "line 1\nline 2\nline 3\nline 4\n";
        let cand = "line 1\nline 2\nline THREE\nline 4\n";
        let diff = format_line_diff("whole.miq", base, cand);
        assert!(diff.contains("whole.miq mismatch"));
        assert!(diff.contains("     1 | line 1"));
        assert!(diff.contains("     2 | line 2"));
        assert!(diff.contains("-    3 | line 3"));
        assert!(diff.contains("+    3 | line THREE"));
    }
}
