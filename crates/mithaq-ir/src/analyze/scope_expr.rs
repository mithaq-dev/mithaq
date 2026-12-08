//! Expression, query, predicate, and write scope validation methods on [`Validator`].

use crate::ir::{
    AggregateOp, Atom, BeforeMsg, DiffTerm, InsertConflict, Items, Join, PickOp, Pred, Query,
    ReadSource, UniqueFilter, UpdateMode, Val, WhereAction, Write,
};

use super::scope::{ScopeCtx, ScopeError, Validator};

impl<'a> Validator<'a> {
    pub(super) fn check_atom(&mut self, ctx_label: &str, atom: &Atom, scope: ScopeCtx) {
        match atom {
            Atom::Input { .. } => {}
            Atom::Fact { read, .. } | Atom::KeyOf { read } => {
                self.check_read_id(ctx_label, *read, scope);
            }
            Atom::Slot { depth, .. } => {
                if *depth >= scope.active_depth {
                    self.errors.push(ScopeError::SlotOutOfBounds {
                        context: ctx_label.to_string(),
                        depth: *depth,
                        active_depth: scope.active_depth,
                    });
                }
            }
            Atom::Old => {
                if !scope.allow_old {
                    self.errors.push(ScopeError::OldOutsideLiveUpdate {
                        context: ctx_label.to_string(),
                    });
                }
            }
        }
    }

    pub(super) fn check_source(&mut self, ctx_label: &str, src: &ReadSource, scope: ScopeCtx) {
        match src {
            ReadSource::Top { read } => self.check_read_id(ctx_label, *read, scope),
            ReadSource::Query { q } => self.check_query(ctx_label, q, scope),
        }
    }

    pub(super) fn check_query(&mut self, ctx_label: &str, q: &Query, scope: ScopeCtx) {
        match q {
            Query::Scan { kind, when } => {
                self.check_kind(ctx_label, *kind);
                if let Some(p) = when {
                    let inner_scope = ScopeCtx {
                        active_depth: scope.active_depth + 1,
                        allow_old: false,
                        read_count: scope.read_count,
                    };
                    self.check_pred(ctx_label, p, inner_scope);
                }
            }
            Query::Limit { inner, n, .. } => {
                self.check_query(ctx_label, inner, scope);
                self.check_val(ctx_label, n, scope);
            }
            Query::Filter { inner, when } => {
                self.check_query(ctx_label, inner, scope);
                let inner_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                self.check_pred(ctx_label, when, inner_scope);
            }
            Query::AsWritten { inner, .. } => self.check_query(ctx_label, inner, scope),
        }
    }

    pub(super) fn check_joins(&mut self, ctx_label: &str, joins: &[Join], mut scope: ScopeCtx) -> ScopeCtx {
        for j in joins {
            self.check_source(ctx_label, &j.source, scope);
            for (_, v) in &j.on {
                self.check_val(ctx_label, v, scope);
            }
            scope.active_depth += 1;
        }
        scope
    }

    pub(super) fn check_pick_op(&mut self, ctx_label: &str, op: &PickOp, scope: ScopeCtx) {
        match op {
            PickOp::Order(o) => self.check_val(ctx_label, o.index(), scope),
            PickOp::Aggregate(a) => self.check_agg_op(ctx_label, a, scope),
        }
    }

    pub(super) fn check_agg_op(&mut self, ctx_label: &str, op: &AggregateOp, scope: ScopeCtx) {
        match op {
            AggregateOp::Count | AggregateOp::Sum { .. } | AggregateOp::Max { .. } | AggregateOp::Min { .. } => {}
            AggregateOp::SumJoined { joins, body } => {
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                self.check_val(ctx_label, body, body_scope);
            }
        }
    }

    pub(super) fn check_items(&mut self, ctx_label: &str, items: &Items, scope: ScopeCtx) {
        match items {
            Items::List { .. } => {}
            Items::Source { s } => self.check_source(ctx_label, s, scope),
            Items::Opaque { v } => self.check_val(ctx_label, v, scope),
        }
    }

    pub(super) fn check_val(&mut self, ctx_label: &str, v: &Val, scope: ScopeCtx) {
        match v {
            Val::Const { .. } => {}
            Val::Atom { a } | Val::Holds { a } => self.check_atom(ctx_label, a, scope),
            Val::Bin { l, r, .. } => {
                self.check_val(ctx_label, l, scope);
                self.check_val(ctx_label, r, scope);
            }
            Val::Ite { cond, t, f } => {
                self.check_pred(ctx_label, cond, scope);
                self.check_val(ctx_label, t, scope);
                self.check_val(ctx_label, f, scope);
            }
            Val::Apply { args, .. } => {
                for a in args {
                    self.check_val(ctx_label, a, scope);
                }
            }
            Val::InList { v, .. } => self.check_val(ctx_label, v, scope),
            Val::OpaqueRead { reads, .. } => {
                for &r in reads {
                    self.check_read_id(ctx_label, r, scope);
                }
            }
            Val::OpaqueFold { sources, args, .. } => {
                for s in sources {
                    self.check_source(ctx_label, s, scope);
                }
                for a in args {
                    self.check_val(ctx_label, a, scope);
                }
            }
            Val::OrderStatistic { source, op, .. } => {
                self.check_source(ctx_label, source, scope);
                self.check_val(ctx_label, op.index(), scope);
            }
            Val::Aggregate { source, op, .. } => {
                self.check_source(ctx_label, source, scope);
                self.check_agg_op(ctx_label, op, scope);
            }
            Val::Among { source, v } => {
                self.check_source(ctx_label, source, scope);
                self.check_val(ctx_label, v, scope);
            }
            Val::ListFold { joins, body, extra, .. } => {
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                self.check_val(ctx_label, body, body_scope);
                for v in extra {
                    self.check_val(ctx_label, v, body_scope);
                }
            }
            Val::Carries { read, scope: sc, .. } => {
                self.check_read_id(ctx_label, *read, scope);
                for (r, _) in sc {
                    self.check_read_id(ctx_label, *r, scope);
                }
            }
        }
    }

    pub(super) fn check_pred(&mut self, ctx_label: &str, p: &Pred, scope: ScopeCtx) {
        match p {
            Pred::Cmp { l, r, .. } => {
                self.check_val(ctx_label, l, scope);
                self.check_val(ctx_label, r, scope);
            }
            Pred::Holds { a } => self.check_atom(ctx_label, a, scope),
            Pred::InList { v, .. } => self.check_val(ctx_label, v, scope),
            Pred::InTuple { pairs, .. } => {
                for (v, _) in pairs {
                    self.check_val(ctx_label, v, scope);
                }
            }
            Pred::Not { p } => self.check_pred(ctx_label, p, scope),
            Pred::And { ps } | Pred::Or { ps } => {
                for sub in ps {
                    self.check_pred(ctx_label, sub, scope);
                }
            }
            Pred::Found { source } => {
                self.check_source(ctx_label, source, scope);
            }
            Pred::CountAtLeast { source, n } => {
                self.check_source(ctx_label, source, scope);
                self.check_val(ctx_label, n, scope);
            }
            Pred::Follow { kind, key, when } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, scope);
                let inner_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                self.check_pred(ctx_label, when, inner_scope);
            }
            Pred::Diffs {
                read,
                kind,
                key,
                terms,
                ..
            } => {
                self.check_read_id(ctx_label, *read, scope);
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, scope);
                for t in terms {
                    if let DiffTerm::Val { v } = t {
                        self.check_val(ctx_label, v, scope);
                    }
                }
            }
            Pred::Unmarked { read } => self.check_read_id(ctx_label, *read, scope),
            Pred::Every { items, joins, body } => {
                self.check_items(ctx_label, items, scope);
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                self.check_pred(ctx_label, body, body_scope);
            }
        }
    }

    pub(super) fn check_unique_filter(&mut self, ctx_label: &str, filter: &UniqueFilter, scope: ScopeCtx) {
        if let UniqueFilter::WherePred { when } = filter {
            let rec_scope = ScopeCtx {
                active_depth: scope.active_depth + 1,
                allow_old: false,
                read_count: scope.read_count,
            };
            self.check_pred(ctx_label, when, rec_scope);
        }
    }

    pub(super) fn check_write(&mut self, ctx_label: &str, w: &Write, scope: ScopeCtx) {
        let no_old = ScopeCtx {
            allow_old: false,
            ..scope
        };
        match w {
            Write::Insert {
                kind,
                key,
                fields,
                on_conflict,
            } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
                for (_, v) in fields {
                    self.check_val(ctx_label, v, no_old);
                }
                if let InsertConflict::Nothing { filter, .. } = on_conflict {
                    self.check_unique_filter(ctx_label, filter, no_old);
                }
            }
            Write::Set {
                kind,
                key,
                mode,
                if_absent,
                ..
            } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
                match mode {
                    UpdateMode::Fixed { val, .. } | UpdateMode::ValueCas { val, .. } => {
                        self.check_val(ctx_label, val, no_old);
                    }
                    UpdateMode::Live { val } => {
                        let live_scope = ScopeCtx {
                            allow_old: true,
                            ..scope
                        };
                        self.check_val(ctx_label, val, live_scope);
                    }
                }
                if let Some(absent) = if_absent {
                    for (_, v) in absent {
                        self.check_val(ctx_label, v, no_old);
                    }
                }
            }
            Write::Delete { kind, key, .. } | Write::Unset { kind, key, .. } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
            }
            Write::Fill { kind, key, val, .. } => {
                self.check_kind(ctx_label, *kind);
                self.check_val(ctx_label, key, no_old);
                self.check_val(ctx_label, val, no_old);
            }
            Write::WhereOp { query, action } => {
                self.check_query(ctx_label, query, no_old);
                if let WhereAction::Set { val, .. } = action {
                    let action_scope = ScopeCtx {
                        active_depth: scope.active_depth + 1,
                        allow_old: false,
                        read_count: scope.read_count,
                    };
                    self.check_val(ctx_label, val, action_scope);
                }
            }
            Write::SetOneOf { kind, among, change, pick_into, .. } => {
                self.check_kind(ctx_label, *kind);
                // `among` and `change` are read on the candidate record, one binder deeper
                let row = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: true,
                    read_count: scope.read_count,
                };
                self.check_pred(ctx_label, among, row);
                self.check_val(ctx_label, change, row);
                if let Some(p) = pick_into {
                    self.check_kind(ctx_label, p.kind);
                    self.check_val(ctx_label, &p.key, no_old);
                }
            }
            Write::Message { arena, kind, payload } => {
                self.check_arena(ctx_label, *arena);
                self.check_kind(ctx_label, *kind);
                for (_, v) in payload {
                    self.check_val(ctx_label, v, no_old);
                }
            }
            Write::When { cond, body } => {
                self.check_pred(ctx_label, cond, no_old);
                for sub in body {
                    self.check_write(ctx_label, sub, no_old);
                }
            }
            Write::Each {
                items,
                joins,
                cond,
                body,
            } => {
                self.check_items(ctx_label, items, no_old);
                let item_scope = ScopeCtx {
                    active_depth: scope.active_depth + 1,
                    allow_old: false,
                    read_count: scope.read_count,
                };
                let body_scope = self.check_joins(ctx_label, joins, item_scope);
                if let Some(c) = cond {
                    self.check_pred(ctx_label, c, body_scope);
                }
                for sub in body {
                    self.check_write(ctx_label, sub, body_scope);
                }
            }
        }
    }

    pub(super) fn check_before(&mut self, ctx_label: &str, msg: &BeforeMsg, scope: ScopeCtx) {
        self.check_arena(ctx_label, msg.arena);
        for w in &msg.writes {
            self.check_write(ctx_label, w, scope);
        }
        for (_, v) in &msg.notes {
            self.check_val(ctx_label, v, scope);
        }
    }

    pub(super) fn check_write_path(&mut self, ctx_label: &str, writes: &[Write], path: &[u64]) {
        if path.is_empty() {
            self.errors.push(ScopeError::WritePathOutOfBounds {
                context: ctx_label.to_string(),
                write_path: path.to_vec(),
            });
            return;
        }
        let mut current_list = writes;
        for (step_idx, &idx) in path.iter().enumerate() {
            let Some(node) = current_list.get(idx as usize) else {
                self.errors.push(ScopeError::WritePathOutOfBounds {
                    context: ctx_label.to_string(),
                    write_path: path.to_vec(),
                });
                return;
            };
            if step_idx + 1 < path.len() {
                match node {
                    Write::When { body, .. } | Write::Each { body, .. } => {
                        current_list = body;
                    }
                    _ => {
                        self.errors.push(ScopeError::WritePathOutOfBounds {
                            context: ctx_label.to_string(),
                            write_path: path.to_vec(),
                        });
                        return;
                    }
                }
            }
        }
    }

}
