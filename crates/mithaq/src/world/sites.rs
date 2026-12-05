use super::*;
// ---------------------------------------------------------------- sites

/// One write a `world.write(..)` site can make, from its tokens.
#[derive(Debug)]
#[allow(missing_docs)]
pub struct SiteWrite {
    pub kind: &'static str,
    pub op: &'static str,
    pub fields: &'static [&'static str],
    pub mark: bool,
}

/// A `world.write(..)` site, listed by `#[deed]` / `#[deed_part]` from the tokens.
#[derive(Debug)]
#[allow(missing_docs)]
pub struct Site {
    pub id: &'static str,
    pub file: &'static str,
    pub line: u32,
    pub part: &'static str,
    pub writes: &'static [SiteWrite],
}

#[allow(missing_docs)]
impl Site {
    pub fn at(&self) -> String {
        let f = self.file.rsplit_once("src/").map(|(_, r)| r).unwrap_or(self.file);
        format!("{f}:{}", self.line)
    }
}

fn family(op: &str) -> &'static str {
    match op {
        "insert" => "insert",
        "insert_or_same" | "insert_or_nothing" | "outbox" => "insert_or_same",
        "set" | "set_with" | "upsert" => "set",
        "delete" => "delete",
        "delete_if_present" => "delete_if_present",
        "insert_all" | "replace_all" => "all",
        "delete_all" => "delete_all",
        "send" => "send",
        _ => "?",
    }
}

/// Does the site list this write? `None` if it does; else why not.
pub fn site_admits(site: &Site, w: &Write, mark: bool) -> Option<String> {
    let kind = w.kind();
    let of_kind: Vec<&SiteWrite> = site.writes.iter().filter(|s| (s.kind == kind || s.kind == "?") && s.mark == mark).collect();
    if of_kind.is_empty() {
        return Some(format!("{} of {kind}: the site writes {}", w.op(), site.writes.iter().map(|s| s.kind).collect::<Vec<_>>().join(", ")));
    }
    let ok_op = |s: &SiteWrite| {
        s.op == "?"
            || match w {
                Write::Insert { same, .. } => family(s.op) == if *same { "insert_or_same" } else { "insert" } || (!same && s.op == "upsert") || family(s.op) == "all",
                Write::Set { if_absent, .. } => family(s.op) == "set" && (if_absent.is_none() || s.op == "upsert"),
                Write::Delete { if_present, .. } => family(s.op) == if *if_present { "delete_if_present" } else { "delete" },
                Write::DeleteWhere { .. } => s.op == "replace_all" || s.op == "delete_all",
                Write::InsertAll { .. } => s.op == "insert_all",
                Write::ReplaceAll { .. } => s.op == "replace_all",
                Write::Each { .. } => true,
                Write::Message { .. } => s.op == "send",
                Write::Take { .. } => s.op == "take",
            }
    };
    let matching: Vec<&&SiteWrite> = of_kind.iter().filter(|s| ok_op(s)).collect();
    if matching.is_empty() {
        return Some(format!("{} of {kind}: the site does not {}", w.op(), w.op()));
    }
    if let Write::Set { sets, .. } = w {
        let fields: Vec<&str> = of_kind.iter().filter(|s| family(s.op) == "set" || s.op == "?").flat_map(|s| s.fields.iter().copied()).collect();
        for (f, _) in sets {
            if !fields.contains(&"*") && !fields.contains(&f.as_str()) {
                return Some(format!("set of {kind}.{f}: the site sets {}", fields.join(", ")));
            }
        }
    }
    None
}

