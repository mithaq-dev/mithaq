//! The runtime's connection to Postgres, in its native protocol.
//!
//! - **Typed parameters.** The planner writes a statement with its values in it, each typed
//!   (`'..'::uuid`, `'..'::timestamptz`, a number, a text); `shape` lifts every value into a
//!   parameter (`$1::uuid`) and keeps it, decoded, beside the statement. The statement without its
//!   values (its shape) is prepared once per connection (`prepare_typed`, the parameters' types
//!   stated) and cached; values go in binary; columns come back in binary and are decoded in their
//!   own types (`V`): no `::text` in a select list.
//! - A shape not prepared yet costs one more trip first (all of a batch's new shapes in one),
//!   counted apart (`prepares`).
//! - **A landing as a function.** `land` calls a generated plpgsql function per landing shape,
//!   created on its first use (on this connection), with its values in five typed arrays.
//!
//! Round trips are counted per batch (`trips`); `rtt` is waited once per trip, as a network would.

use bytes::BytesMut;
use futures_util::future::join_all;
use mithaq::inspect::Value;
use postgres_protocol::types as pt;
use std::error::Error as StdError;
use std::time::Duration;
use tokio_postgres::types::{to_sql_checked, FromSql, IsNull, Kind, ToSql, Type};
use tokio_postgres::{NoTls, SimpleQueryMessage, Statement};

pub type Rows = Vec<Vec<Option<String>>>;
type BoxErr = Box<dyn StdError + Sync + Send>;

/// Unix epoch to Postgres's epoch, in microseconds and in days.
const PG_EPOCH_US: i64 = 946_684_800_000_000;
const PG_EPOCH_DAYS: i64 = 10_957;
const DAY_US: i64 = 86_400_000_000;

/// A parameter's type: the types the planner writes values in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PT {
    Uuid,
    Ts,
    Date,
    I8,
    Text,
    Bool,
    UuidA,
    TsA,
    DateA,
    I8A,
    TextA,
}

impl PT {
    /// The type's SQL name.
    pub fn sql(self) -> &'static str {
        match self {
            PT::Uuid => "uuid",
            PT::Ts => "timestamptz",
            PT::Date => "date",
            PT::I8 => "int8",
            PT::Text => "text",
            PT::Bool => "boolean",
            PT::UuidA => "uuid[]",
            PT::TsA => "timestamptz[]",
            PT::DateA => "date[]",
            PT::I8A => "int8[]",
            PT::TextA => "text[]",
        }
    }

    fn of_cast(t: &str) -> Option<PT> {
        Some(match t {
            "uuid" => PT::Uuid,
            "timestamptz" => PT::Ts,
            "date" => PT::Date,
            "int8" | "bigint" => PT::I8,
            "text" => PT::Text,
            "boolean" | "bool" => PT::Bool,
            "uuid[]" => PT::UuidA,
            "timestamptz[]" => PT::TsA,
            "date[]" => PT::DateA,
            "int8[]" => PT::I8A,
            "text[]" => PT::TextA,
            _ => return None,
        })
    }
    pub fn ty(self) -> Type {
        match self {
            PT::Uuid => Type::UUID,
            PT::Ts => Type::TIMESTAMPTZ,
            PT::Date => Type::DATE,
            PT::I8 => Type::INT8,
            PT::Text => Type::TEXT,
            PT::Bool => Type::BOOL,
            PT::UuidA => Type::UUID_ARRAY,
            PT::TsA => Type::TIMESTAMPTZ_ARRAY,
            PT::DateA => Type::DATE_ARRAY,
            PT::I8A => Type::INT8_ARRAY,
            PT::TextA => Type::TEXT_ARRAY,
        }
    }
    fn elem(self) -> Option<PT> {
        Some(match self {
            PT::UuidA => PT::Uuid,
            PT::TsA => PT::Ts,
            PT::DateA => PT::Date,
            PT::I8A => PT::I8,
            PT::TextA => PT::Text,
            _ => return None,
        })
    }
    /// The slot a value takes in a landing function's arguments: one typed array per type; an
    /// array value travels as its text (the statement casts it, `_t[3]::uuid[]`).
    fn group(self) -> usize {
        match self {
            PT::Uuid => 0,
            PT::Ts => 1,
            PT::Date => 2,
            PT::I8 => 3,
            PT::Bool => 5,
            _ => 4,
        }
    }
}

/// The landing function's argument arrays, by `PT::group`.
pub const GROUPS: [(&str, &str); 6] = [("_u", "uuid[]"), ("_z", "timestamptz[]"), ("_d", "date[]"), ("_i", "int8[]"), ("_t", "text[]"), ("_b", "boolean[]")];

/// A parameter's value, decoded from the literal the planner wrote.
#[derive(Clone, Debug, PartialEq)]
pub enum P {
    Null,
    Uuid([u8; 16]),
    Ts(i64),
    Date(i32),
    I8(i64),
    Text(String),
    Bool(bool),
    Arr(Vec<P>),
}

/// One parameter: its type, its value, and the literal as written (shown, and an array's text in a
/// landing function).
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub ty: PT,
    pub v: P,
    pub raw: Option<String>,
}

fn enc(ty: PT, v: &P, out: &mut BytesMut) -> Result<IsNull, BoxErr> {
    match (ty, v) {
        (_, P::Null) => return Ok(IsNull::Yes),
        (PT::Uuid, P::Uuid(b)) => pt::uuid_to_sql(*b, out),
        (PT::Ts, P::Ts(us)) => pt::timestamp_to_sql(*us, out),
        (PT::Date, P::Date(d)) => pt::date_to_sql(*d, out),
        (PT::I8, P::I8(i)) => pt::int8_to_sql(*i, out),
        (PT::Text, P::Text(t)) => pt::text_to_sql(t, out),
        (PT::Bool, P::Bool(b)) => pt::bool_to_sql(*b, out),
        (a, P::Arr(items)) => {
            let e = a.elem().ok_or("an array value for a scalar type")?;
            let dims = if items.is_empty() { vec![] } else { vec![pt::ArrayDimension { len: items.len() as i32, lower_bound: 1 }] };
            pt::array_to_sql(dims, e.ty().oid(), items.iter(), |x, buf| enc_elem(e, x, buf), out)?;
        }
        (t, v) => return Err(format!("a {v:?} for a {t:?} parameter").into()),
    }
    Ok(IsNull::No)
}

fn enc_elem(ty: PT, v: &P, out: &mut BytesMut) -> Result<postgres_protocol::IsNull, BoxErr> {
    Ok(match enc(ty, v, out)? {
        IsNull::Yes => postgres_protocol::IsNull::Yes,
        IsNull::No => postgres_protocol::IsNull::No,
    })
}

impl ToSql for Param {
    fn to_sql(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxErr> {
        enc(self.ty, &self.v, out)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    to_sql_checked!();
}

/// A landing function's argument: one typed array.
#[derive(Debug)]
struct Group(usize, Vec<P>);

impl ToSql for Group {
    fn to_sql(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxErr> {
        let e = match self.0 {
            0 => PT::Uuid,
            1 => PT::Ts,
            2 => PT::Date,
            3 => PT::I8,
            5 => PT::Bool,
            _ => PT::Text,
        };
        let dims = if self.1.is_empty() { vec![] } else { vec![pt::ArrayDimension { len: self.1.len() as i32, lower_bound: 1 }] };
        pt::array_to_sql(dims, e.ty().oid(), self.1.iter(), |x, buf| enc_elem(e, x, buf), out)?;
        Ok(IsNull::No)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    to_sql_checked!();
}

// ---------------------------------------------------------------- literals into parameters

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn num(s: &str) -> Result<i64, String> {
    s.parse::<i64>().map_err(|_| format!("not a number: {s:?}"))
}

fn parse_day(s: &str) -> Result<i64, String> {
    let p: Vec<&str> = s.splitn(3, '-').collect();
    if p.len() != 3 {
        return Err(format!("not a day: {s:?}"));
    }
    Ok(days_from_civil(num(p[0])?, num(p[1])?, num(p[2])?))
}

fn parse_instant(s: &str) -> Result<i64, String> {
    let s = s.strip_suffix("+00").ok_or_else(|| format!("not a UTC instant: {s:?}"))?;
    let (day, time) = s.split_once(' ').ok_or_else(|| format!("not an instant: {s:?}"))?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let t: Vec<&str> = hms.split(':').collect();
    if t.len() != 3 || frac.len() > 6 {
        return Err(format!("not an instant: {s:?}"));
    }
    let us = num(&format!("{frac:0<6}"))?;
    Ok(parse_day(day)? * DAY_US + num(t[0])? * 3_600_000_000 + num(t[1])? * 60_000_000 + num(t[2])? * 1_000_000 + us)
}

pub(crate) fn parse_uuid(s: &str) -> Result<[u8; 16], String> {
    let h: String = s.chars().filter(|c| *c != '-').collect();
    if h.len() != 32 {
        return Err(format!("not a uuid: {s:?}"));
    }
    let mut b = [0u8; 16];
    for (i, x) in b.iter_mut().enumerate() {
        *x = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).map_err(|_| format!("not a uuid: {s:?}"))?;
    }
    Ok(b)
}

/// The elements of an array literal as Postgres writes it (`{a,"b c",NULL}`).
pub(crate) fn array_items(s: &str) -> Result<Vec<Option<String>>, String> {
    let inner = s.strip_prefix('{').and_then(|x| x.strip_suffix('}')).ok_or_else(|| format!("not an array: {s:?}"))?;
    let mut out = Vec::new();
    if inner.is_empty() {
        return Ok(out);
    }
    let mut cur = String::new();
    let mut quoted = false;
    let mut was_quoted = false;
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            '\\' if quoted => cur.push(chars.next().unwrap_or('\\')),
            ',' if !quoted => {
                out.push(if !was_quoted && cur.eq_ignore_ascii_case("null") { None } else { Some(std::mem::take(&mut cur)) });
                cur.clear();
                was_quoted = false;
            }
            c => cur.push(c),
        }
    }
    out.push(if !was_quoted && cur.eq_ignore_ascii_case("null") { None } else { Some(cur) });
    Ok(out)
}

fn parse_val(ty: PT, s: &str) -> Result<P, String> {
    Ok(match ty {
        PT::Uuid => P::Uuid(parse_uuid(s)?),
        PT::Ts => P::Ts(parse_instant(s)? - PG_EPOCH_US),
        PT::Date => P::Date((parse_day(s)? - PG_EPOCH_DAYS) as i32),
        PT::I8 => P::I8(num(s)?),
        PT::Text => P::Text(s.to_string()),
        PT::Bool => P::Bool(matches!(s, "t" | "true")),
        a => {
            let e = a.elem().expect("an array type");
            P::Arr(array_items(s)?.into_iter().map(|x| x.map_or(Ok(P::Null), |x| parse_val(e, &x))).collect::<Result<_, _>>()?)
        }
    })
}

/// A statement as a shape and its values: `parts[0] $1 parts[1] $2 ..`.
#[derive(Clone, Debug, Default)]
pub struct Shaped {
    pub parts: Vec<String>,
    pub params: Vec<Param>,
    /// `text`, made once when shaped (a plan's statement is sent with new values many times; its
    /// text is its prepared statement's name).
    pub sql: Option<std::sync::Arc<str>>,
}

impl Shaped {
    /// The statement's text, as prepared (made once).
    pub fn key(&self) -> std::borrow::Cow<'_, str> {
        match &self.sql {
            Some(s) => std::borrow::Cow::Borrowed(s),
            None => std::borrow::Cow::Owned(self.text()),
        }
    }

    /// The statement with `$n` for its values: what is prepared.
    pub fn text(&self) -> String {
        let mut s = String::with_capacity(self.parts.iter().map(|p| p.len() + 4).sum());
        for (i, p) in self.parts.iter().enumerate() {
            s.push_str(p);
            if i < self.params.len() {
                s.push('$');
                s.push_str(&(i + 1).to_string());
            }
        }
        s
    }

    pub fn types(&self) -> Vec<Type> {
        self.params.iter().map(|p| p.ty.ty()).collect()
    }

    /// The shape as a landing function's body: each value its group's array slot (`_u[2]`), and
    /// the arrays to call it with.
    fn in_function(&self) -> (String, [Vec<P>; 6]) {
        let mut groups: [Vec<P>; 6] = Default::default();
        let mut s = String::new();
        for (i, p) in self.parts.iter().enumerate() {
            s.push_str(p);
            if let Some(x) = self.params.get(i) {
                let g = x.ty.group();
                let v = match (&x.v, x.ty.elem()) {
                    (P::Null, _) => P::Null,
                    (_, Some(_)) => P::Text(x.raw.clone().unwrap_or_default()),
                    (v, None) => v.clone(),
                };
                groups[g].push(v);
                s.push_str(&format!("{}[{}]", GROUPS[g].0, groups[g].len()));
            }
        }
        (s, groups)
    }

    /// The values, for display: `$1 = '..'`. The statement as `psql` can run it again: prepared
    /// with its parameters' types, executed with its values as typed literals.
    pub fn replay(&self, name: &str) -> String {
        let tys: Vec<&str> = self.params.iter().map(|p| p.ty.sql()).collect();
        let lits: Vec<String> = self.params.iter().map(|p| match &p.raw {
            None => format!("NULL::{}", p.ty.sql()),
            Some(r) => format!("{}::{}", crate::sql::quote(r), p.ty.sql()),
        }).collect();
        let head = if tys.is_empty() { String::new() } else { format!("({})", tys.join(", ")) };
        let args = if lits.is_empty() { String::new() } else { format!("({})", lits.join(", ")) };
        format!("PREPARE {name}{head} AS {};\nEXECUTE {name}{args};\nDEALLOCATE {name};", self.text())
    }

    pub fn values(&self) -> String {
        self.params.iter().enumerate().map(|(i, p)| format!("${} = {}", i + 1, p.raw.as_deref().map(|r| format!("'{r}'")).unwrap_or("NULL".into()))).collect::<Vec<_>>().join(", ")
    }
}

/// Lift every value of a statement the planner wrote into a typed parameter. A string literal
/// takes the type of its cast (`'..'::uuid`), else `text`; a number is `int8`; a `NULL` with a
/// cast is a parameter of that type. Kept as written: `true`/`false`, a bare `NULL`, a message
/// (`RAISE EXCEPTION '..'`), an `interval '..'`, and the `1` of `SELECT 1`/`PERFORM 1`.
pub fn shape(sql: &str) -> Result<Shaped, String> {
    let b = sql.as_bytes();
    let mut out = Shaped::default();
    let mut cur: Vec<u8> = Vec::with_capacity(b.len());
    let mut last = String::new();
    let mut i = 0;
    let cast_at = |j: usize| -> Option<&str> {
        let rest = sql.get(j..)?.strip_prefix("::")?;
        let n = rest.bytes().take_while(|c| c.is_ascii_alphanumeric() || *c == b'_').count();
        let n = if rest[n..].starts_with("[]") { n + 2 } else { n };
        Some(&rest[..n])
    };
    while i < b.len() {
        let c = b[i];
        if c == b'"' {
            let start = i;
            i += 1;
            while i < b.len() {
                if b[i] == b'"' {
                    if b.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            cur.extend_from_slice(&b[start..i]);
            last.clear();
            continue;
        }
        if c == b'\'' {
            let start = i;
            let mut lit = Vec::new();
            i += 1;
            while i < b.len() {
                if b[i] == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        lit.push(b'\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                lit.push(b[i]);
                i += 1;
            }
            i = (i + 1).min(b.len());
            if last == "EXCEPTION" || last == "INTERVAL" {
                cur.extend_from_slice(&b[start..i]);
                last.clear();
                continue;
            }
            let lit = String::from_utf8(lit).map_err(|e| e.to_string())?;
            let ty = cast_at(i).and_then(PT::of_cast).unwrap_or(PT::Text);
            let v = parse_val(ty, &lit)?;
            out.parts.push(String::from_utf8(std::mem::take(&mut cur)).map_err(|e| e.to_string())?);
            out.params.push(Param { ty, v, raw: Some(lit) });
            last.clear();
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &sql[start..i];
            if w.eq_ignore_ascii_case("null") {
                if let Some(ty) = cast_at(i).and_then(PT::of_cast) {
                    out.parts.push(String::from_utf8(std::mem::take(&mut cur)).map_err(|e| e.to_string())?);
                    out.params.push(Param { ty, v: P::Null, raw: None });
                    last.clear();
                    continue;
                }
            }
            cur.extend_from_slice(w.as_bytes());
            last = w.to_ascii_uppercase();
            continue;
        }
        if c == b'$' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            cur.extend_from_slice(&b[start..i]);
            last.clear();
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if last == "SELECT" || last == "PERFORM" {
                cur.extend_from_slice(&b[start..i]);
            } else {
                // a negative number written `-5` (not `a - 5`): its sign is its value's
                let neg = cur.last() == Some(&b'-') && !matches!(cur.iter().rev().nth(1), Some(c) if c.is_ascii_alphanumeric() || matches!(*c, b')' | b'"' | b']' | b'_' | b'\''));
                if neg {
                    cur.pop();
                }
                out.parts.push(String::from_utf8(std::mem::take(&mut cur)).map_err(|e| e.to_string())?);
                let t = &sql[start..i];
                let n = num(t)?;
                let (n, raw) = if neg { (-n, format!("-{t}")) } else { (n, t.to_string()) };
                out.params.push(Param { ty: PT::I8, v: P::I8(n), raw: Some(raw) });
            }
            last.clear();
            continue;
        }
        if !c.is_ascii_whitespace() {
            last.clear();
        }
        cur.push(c);
        i += 1;
    }
    out.parts.push(String::from_utf8(cur).map_err(|e| e.to_string())?);
    out.sql = Some(out.text().into());
    Ok(out)
}

// ---------------------------------------------------------------- columns in their own types

pub struct V(pub Value);

fn array_text(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => if *b { "t" } else { "f" }.into(),
        Value::Text(t) => {
            let plain = !t.is_empty() && !t.eq_ignore_ascii_case("null") && !t.chars().any(|c| c.is_whitespace() || matches!(c, '{' | '}' | ',' | '"' | '\\'));
            if plain {
                t.clone()
            } else {
                format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
            }
        }
        Value::List(_) => "?".into(),
    }
}

fn decode(ty: &Type, raw: &[u8]) -> Result<Value, BoxErr> {
    Ok(match *ty {
        Type::UUID => {
            let b = pt::uuid_from_sql(raw)?;
            let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
            Value::Text(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
        }
        Type::TIMESTAMPTZ | Type::TIMESTAMP => Value::Int(pt::timestamp_from_sql(raw)? + PG_EPOCH_US),
        Type::DATE => Value::Int((pt::date_from_sql(raw)? as i64 + PG_EPOCH_DAYS) * DAY_US),
        Type::INT2 => Value::Int(pt::int2_from_sql(raw)? as i64),
        Type::INT4 => Value::Int(pt::int4_from_sql(raw)? as i64),
        Type::INT8 => Value::Int(pt::int8_from_sql(raw)?),
        Type::OID => Value::Int(pt::oid_from_sql(raw)? as i64),
        Type::BOOL => Value::Bool(pt::bool_from_sql(raw)?),
        Type::BYTEA => Value::Text(format!("\\x{}", raw.iter().map(|x| format!("{x:02x}")).collect::<String>())),
        Type::JSONB => Value::Text(std::str::from_utf8(raw.get(1..).unwrap_or_default())?.to_string()),
        Type::FLOAT8 => Value::Int(pt::float8_from_sql(raw)? as i64),
        Type::INTERVAL => {
            let us = i64::from_be_bytes(raw[..8].try_into()?);
            let days = i32::from_be_bytes(raw[8..12].try_into()?) as i64;
            let months = i32::from_be_bytes(raw[12..16].try_into()?) as i64;
            Value::Int(us + (days + 30 * months) * DAY_US)
        }
        Type::VOID => Value::Null,
        _ => match ty.kind() {
            Kind::Domain(base) => decode(base, raw)?,
            Kind::Array(elem) => {
                use fallible_iterator::FallibleIterator;
                let a = pt::array_from_sql(raw)?;
                let items: Vec<Option<&[u8]>> = a.values().collect()?;
                let vals: Result<Vec<String>, BoxErr> = items.into_iter().map(|x| Ok(array_text(&x.map(|r| decode(elem, r)).transpose()?.unwrap_or(Value::Null)))).collect();
                Value::Text(format!("{{{}}}", vals?.join(",")))
            }
            // an enum's label, a text, a `json`: the bytes as text
            _ => Value::Text(std::str::from_utf8(raw)?.to_string()),
        },
    })
}

impl<'a> FromSql<'a> for V {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<V, BoxErr> {
        decode(ty, raw).map(V)
    }
    fn from_sql_null(_: &Type) -> Result<V, BoxErr> {
        Ok(V(Value::Null))
    }
    fn accepts(_: &Type) -> bool {
        true
    }
}

// ---------------------------------------------------------------- the connection

/// One statement of a batch: a shape with its values, or a statement sent as it is (a `DO` block,
/// a lock taken again before a retry's reads), through the simple protocol.
#[derive(Clone, Debug)]
pub enum Stmt {
    Shaped(Shaped),
    Raw(String),
}

impl Stmt {
    pub fn of(sql: &str) -> Result<Stmt, String> {
        shape(sql).map(Stmt::Shaped)
    }
    /// As shown: the shape, and its values on the next line.
    pub fn show(&self) -> String {
        match self {
            Stmt::Shaped(s) if s.params.is_empty() => s.text(),
            Stmt::Shaped(s) => format!("{}\n  -- {}", s.text(), s.values()),
            Stmt::Raw(r) => r.clone(),
        }
    }
}

/// One connection from the pool (deadpool-postgres), shared by every `Conn` handle made from it
/// (`share`) on one thread.
///
/// Requests share it safely because each round is sent whole in one poll: a batch's statements
/// (`BEGIN.. COMMIT` included) are queued on the connection one after another, before any other
/// request's, and answered in that order; a landing call outside `BEGIN` is its own transaction. A
/// request that keeps a transaction open across round trips (the engine: a retry, a strategy that
/// locks while reading) holds the connection alone for its duration (`hold`).
///
/// Its prepared statements are the connection's own (deadpool's statement cache, kept with the
/// connection the pool manages across checkouts); a connection that broke is given back (the pool
/// drops it) and another taken, whose statements and landing calls are prepared again on first use.
struct Shared {
    obj: std::cell::RefCell<Option<std::rc::Rc<deadpool_postgres::Object>>>,
    pool: deadpool_postgres::Pool,
    /// Held exclusively by a request with a transaction open across trips; shared by each batch.
    excl: std::sync::Arc<tokio::sync::RwLock<()>>,
    /// The handles in use (requests sharing it), for the statistics.
    users: std::cell::Cell<u64>,
}

impl Shared {
    /// The connection, taken again from the pool if the one held broke.
    async fn client(&self) -> std::rc::Rc<deadpool_postgres::Object> {
        let cur = self.obj.borrow().clone();
        if let Some(c) = cur {
            if !c.is_closed() {
                return c;
            }
        }
        // a broken one goes back to the pool, which drops it (`RecyclingMethod::Fast`: closed)
        *self.obj.borrow_mut() = None;
        let fresh = std::rc::Rc::new(self.pool.get().await.expect("a connection from the pool"));
        *self.obj.borrow_mut() = Some(fresh.clone());
        fresh
    }
}

/// How long a landing waits at a lock before Postgres ends the wait (`55P03`, retried once, then
/// the request ends as `lockTimeout`): a request's deadline, none in mithaq_runtime today, so 5 s.
pub fn lock_timeout_ms() -> u64 {
    static T: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var("MITHAQ_LOCK_TIMEOUT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(5_000))
}

pub struct Conn {
    sh: std::rc::Rc<Shared>,
    pub rtt: Duration,
    /// Every round trip, prepares included (this handle's).
    pub trips: u64,
    /// The round trips spent preparing a shape new to this connection (a warm connection spends
    /// none).
    pub prepares: u64,
    held: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
    /// A request's reads' transaction is open on this handle.
    pub reading: bool,
    /// Statements sent on this handle; landings timed (an observer is named) and the waits their
    /// locks answered.
    pub stmts: u64,
    pub timed: bool,
    pub waits: Vec<mithaq_runtime::observe::LockWait>,
    /// The records the request on this handle read, by kind and key: the values a set re-check
    /// compares (`sql::AS_READ_VAR`), sent with its landing.
    pub as_read: AsRead,
    /// The keyed request on this handle; the answers row its next landing stores in its
    /// transaction; whether the last landing committed it.
    pub key: Option<mithaq_runtime::keyed::KeyCtx>,
    pub carry: Option<mithaq_runtime::keyed::AnswerRow>,
    pub carried: bool,
    /// The next landing on this handle waits, after its statement `i` (0: before the first), on the
    /// shared advisory key `k` a test holds: `(i, k)`. Used once, then gone (`paused`).
    ///
    /// This forces the order of a race test. The test holds `k` on a connection of its own
    /// (`SELECT pg_advisory_lock(k)`) and sets `conn.pause = Some((0, k))`. The next request on
    /// `conn` then reads and decides, and its commit waits. The test runs a second request whole
    /// on another connection, lets the key go (`SELECT pg_advisory_unlock(k)`), and the first
    /// request commits. The steps written out: `docs/PORTING-AND-GAP-REPORT.md`, step 7.
    pub pause: Option<(usize, i64)>,
}

pub fn answer_insert(r: &mithaq_runtime::keyed::AnswerRow) -> String {
    let hex: String = r.fingerprint.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "INSERT INTO idempotency_keys (caller_id, key, request_hash, response_status, response_body, created_at, expires_at) VALUES ({}::uuid, {}, '\\x{hex}'::bytea, {}, {}::jsonb, to_timestamp({}::float8 / 1000000), to_timestamp({}::float8 / 1000000))",
        crate::sql::quote(&r.caller),
        crate::sql::quote(&r.key),
        r.answer.status,
        crate::sql::quote(&r.answer.body.to_string()),
        r.created_at,
        r.expires_at
    )
}

/// Records read, by kind and key values (in the kind's key order).
#[derive(Default)]
pub struct AsRead(pub std::collections::HashMap<(&'static str, Vec<Value>), mithaq::inspect::RecVals>);

impl AsRead {
    /// The records of a request's reads (`CSnap`: the plan's and the misses'), in place of any before.
    pub fn of_csnap(&mut self, s: &mithaq::inspect::CSnap) {
        self.0.clear();
        for ((kind, kv), r) in &s.recs {
            if let Some(r) = r {
                self.0.insert((kind, kv.clone()), r.clone());
            }
        }
    }

    /// The records of a symbolic snapshot, added (`replace`: in place of any before).
    pub fn of_snapshot(&mut self, s: &mithaq::inspect::Snapshot, replace: bool) {
        if replace {
            self.0.clear();
        }
        for ((kind, _), r) in &s.recs {
            if let (Some(info), Some(r)) = (mithaq::inspect::kind_info(kind), r) {
                let kv: Vec<Value> = info.key.iter().map(|c| r.get(*c).cloned().unwrap_or(Value::Null)).collect();
                self.0.insert((info.name, kv), r.clone());
            }
        }
    }

    /// The records of the kinds `named` (a kind named by a text the landing holds), as the landing
    /// reads them (`sql::AS_READ_VAR`): `{kind: {key text: {field: text | null}}}`.
    fn json(&self, named: &dyn Fn(&str) -> bool) -> String {
        let mut out = serde_json::Map::new();
        for ((kind, kv), r) in &self.0 {
            if !named(kind) {
                continue;
            }
            let fields: serde_json::Map<String, serde_json::Value> = r
                .iter()
                .map(|(f, v)| (f.clone(), crate::sql::as_read_text(crate::sql::ty_of(kind, f), v).map(serde_json::Value::String).unwrap_or(serde_json::Value::Null)))
                .collect();
            let by_key = out.entry(kind.to_string()).or_insert_with(|| serde_json::Value::Object(Default::default()));
            if let serde_json::Value::Object(m) = by_key {
                m.insert(crate::sql::as_read_key(kind, kv), serde_json::Value::Object(fields));
            }
        }
        serde_json::Value::Object(out).to_string()
    }

    /// A landing function's values with the records as read appended (`None`: it reads none).
    pub fn args(&self, f: &LandingFn) -> Option<[Vec<P>; 6]> {
        if !f.create.contains(&format!("{} jsonb;", crate::sql::AS_READ_VAR)) {
            return None;
        }
        let texts = &f.args[4];
        let mut out = f.args.clone();
        out[4].push(P::Text(self.json(&|k| texts.iter().any(|p| matches!(p, P::Text(t) if t == k)))));
        Some(out)
    }

    /// A landing's text (a `DO` block) with the records as read in it (`None`: it reads none).
    pub fn sql(&self, sql: &str) -> Option<String> {
        if !sql.contains(crate::sql::AS_READ_ARG) {
            return None;
        }
        let json = self.json(&|k| sql.contains(&format!("'{k}'")));
        Some(sql.replace(crate::sql::AS_READ_ARG, &crate::sql::quote(&json)))
    }
}

pub type DbResult<T> = Result<T, tokio_postgres::Error>;

/// The landing functions each connection knows (made or found), by the connection deadpool manages
/// (its statement cache's address); forgotten when the pool opens a connection there.
static FUNCS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<usize, std::collections::HashSet<String>>>> = std::sync::LazyLock::new(Default::default);

fn conn_id(c: &deadpool_postgres::ClientWrapper) -> usize {
    std::sync::Arc::as_ptr(&c.statement_cache) as usize
}

/// Connections the pools opened, over the process (each pool's `post_create`).
static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn opened() -> u64 {
    OPENED.load(std::sync::atomic::Ordering::Relaxed)
}

fn deadpool(url: &str, max: usize) -> deadpool_postgres::Pool {
    let mut cfg: tokio_postgres::Config = url.parse().expect("a Postgres url");
    // (`lockWaitsEndByDeadline`) every lock wait on its connections ends by the request's deadline:
    // mithaq_runtime gives a request none, so the default (`lock_timeout_ms`)
    let opts = format!("{} -c lock_timeout={}", cfg.get_options().unwrap_or(""), lock_timeout_ms());
    cfg.options(opts.trim());
    let mgr = deadpool_postgres::Manager::from_config(cfg, NoTls, deadpool_postgres::ManagerConfig { recycling_method: deadpool_postgres::RecyclingMethod::Fast });
    deadpool_postgres::Pool::builder(mgr)
        .max_size(max)
        .post_create(deadpool_postgres::Hook::sync_fn(|c, _| {
            FUNCS.lock().unwrap().remove(&conn_id(c));
            OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }))
        .build()
        .expect("a pool")
}

impl Conn {
    /// A connection of its own: a pool of one, its connection taken.
    pub async fn connect(url: &str, rtt: Duration) -> Conn {
        Conn::from_pool(deadpool(url, 1), rtt).await
    }

    async fn from_pool(pool: deadpool_postgres::Pool, rtt: Duration) -> Conn {
        let obj = pool.get().await.expect("a connection from the pool");
        let sh = Shared { obj: std::cell::RefCell::new(Some(std::rc::Rc::new(obj))), pool, excl: Default::default(), users: std::cell::Cell::new(1) };
        Conn { sh: std::rc::Rc::new(sh), rtt, trips: 0, prepares: 0, held: None, reading: false, stmts: 0, timed: false, waits: vec![], as_read: AsRead::default(), key: None, carry: None, carried: false, pause: None }
    }

    /// Another handle on the same connection (its own counters): requests on one thread share a few
    /// connections, their rounds pipelined on each.
    pub fn share(&self) -> Conn {
        self.sh.users.set(self.sh.users.get() + 1);
        Conn { sh: self.sh.clone(), rtt: self.rtt, trips: 0, prepares: 0, held: None, reading: false, stmts: 0, timed: false, waits: vec![], as_read: AsRead::default(), key: None, carry: None, carried: false, pause: None }
    }

    /// Hold the connection alone (a transaction open across round trips) until `release`.
    pub async fn hold(&mut self) {
        if self.held.is_none() {
            self.held = Some(self.sh.excl.clone().write_owned().await);
        }
    }

    pub fn release(&mut self) {
        self.held = None;
    }

    /// A round's turn on the connection: none while another request holds it alone.
    async fn turn(&self) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        if self.held.is_some() {
            return None;
        }
        Some(self.sh.excl.clone().read_owned().await)
    }

    async fn trip(&mut self) {
        self.trips += 1;
        if !self.rtt.is_zero() {
            tokio::time::sleep(self.rtt).await;
        }
    }

    /// One round trip through the simple protocol: every statement in `sql`, each one's rows as
    /// text (the harness's seeds and checks).
    pub async fn q(&mut self, sql: &str) -> DbResult<Vec<Rows>> {
        self.trip().await;
        let _t = self.turn().await;
        let c = self.sh.client().await;
        let msgs = c.simple_query(sql).await?;
        let mut out = Vec::new();
        let mut cur: Rows = Vec::new();
        for m in msgs {
            match m {
                SimpleQueryMessage::Row(r) => cur.push((0..r.len()).map(|i| r.get(i).map(String::from)).collect()),
                SimpleQueryMessage::CommandComplete(_) => {
                    self.stmts += 1;
                    out.push(std::mem::take(&mut cur))
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Every shape of `batch` prepared on this connection (deadpool's statement cache): the new
    /// ones in one round trip, counted apart; the batch's statements, in order.
    async fn prepare(&mut self, c: &deadpool_postgres::Object, batch: &[Stmt]) -> DbResult<Vec<Option<Statement>>> {
        let before = c.statement_cache.size();
        let got = join_all(batch.iter().map(|s| async move {
            match s {
                Stmt::Shaped(s) => c.prepare_typed_cached(s.key().as_ref(), &s.types()).await.map(Some),
                Stmt::Raw(_) => Ok(None),
            }
        }))
        .await;
        if c.statement_cache.size() > before {
            self.trip().await;
            self.prepares += 1;
        }
        got.into_iter().collect()
    }

    /// One round trip: the statements of `batch`, pipelined, each one's rows in their own types.
    /// The first error is returned once every statement has answered (a `COMMIT` after a failed
    /// statement in the same batch ends its transaction). The batch is queued on the connection
    /// whole, in one poll: no other request's statement comes between them.
    pub async fn send(&mut self, batch: &[Stmt]) -> DbResult<Vec<Vec<Vec<Value>>>> {
        let _t = self.turn().await;
        let c = self.sh.client().await;
        let stmts = self.prepare(&c, batch).await?;
        self.trip().await;
        self.stmts += batch.len() as u64;
        let client: &tokio_postgres::Client = &c;
        let futs = batch.iter().zip(&stmts).map(|(s, st)| async move {
            match s {
                Stmt::Shaped(s) => {
                    let st = st.as_ref().expect("prepared above");
                    let refs: Vec<&(dyn ToSql + Sync)> = s.params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
                    let rows = client.query(st, &refs).await?;
                    Ok(rows.iter().map(|r| (0..r.len()).map(|i| r.try_get::<_, V>(i).map(|v| v.0).unwrap_or(Value::Null)).collect()).collect())
                }
                Stmt::Raw(r) => {
                    let msgs = client.simple_query(r).await?;
                    Ok(msgs
                        .into_iter()
                        .filter_map(|m| match m {
                            SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| r.get(i).map_or(Value::Null, |t| Value::Text(t.to_string()))).collect()),
                            _ => None,
                        })
                        .collect())
                }
            }
        });
        let got: Vec<DbResult<Vec<Vec<Value>>>> = join_all(futs).await;
        let mut out = Vec::with_capacity(got.len());
        let mut first_err = None;
        for g in got {
            match g {
                Ok(rows) => out.push(rows),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    out.push(vec![]);
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// A landing as its function: its call prepared on this connection on first use (one round
    /// trip; the function made first where the database lacks it), then called with its values in
    /// one round trip, `then` (a `COMMIT`) pipelined after it.
    pub async fn land(&mut self, f: &LandingFn, then: Option<&str>) -> DbResult<()> {
        // an observer named: the timed function, its locks' waits answered after its bells the
        // landing held between two of its statements
        let paused_f;
        let f = match self.pause.take() {
            Some((i, k)) => match paused(f, i, k) {
                Some(p) => {
                    paused_f = p;
                    &paused_f
                }
                None => f,
            },
            None => f,
        };
        let timed_f;
        let f = if self.timed {
            timed_f = timed(f);
            &timed_f
        } else {
            f
        };
        // a keyed request's answers row, stored in the landing's transaction: before its `COMMIT`
        // where it runs in one; else the call wrapped in `BEGIN.. COMMIT`, pipelined in the same
        // round trip, the connection this request's alone meanwhile (a failure rolls back)
        self.carried = false;
        let carry = self.carry.take().map(|r| answer_insert(&r));
        let wrap = carry.is_some() && then.is_none();
        let took = wrap && self.held.is_none();
        if took {
            self.hold().await;
        }
        let then_sql: Option<String> = match (&carry, then) {
            (Some(ins), Some(t)) => Some(format!("{ins};\n{t}")),
            (Some(ins), None) => Some(format!("{ins};\nCOMMIT")),
            (None, t) => t.map(String::from),
        };
        let then = then_sql.as_deref();
        let r = self.land_in(f, then, wrap).await;
        if r.is_ok() && carry.is_some() {
            self.carried = true;
        }
        if r.is_err() && wrap {
            let _ = self.exec("ROLLBACK").await;
        }
        if took {
            self.release();
        }
        r
    }

    async fn land_in(&mut self, f: &LandingFn, then: Option<&str>, begin: bool) -> DbResult<()> {
        const TYPES: [Type; 6] = [Type::UUID_ARRAY, Type::TIMESTAMPTZ_ARRAY, Type::DATE_ARRAY, Type::INT8_ARRAY, Type::TEXT_ARRAY, Type::BOOL_ARRAY];
        let _t = self.turn().await;
        let c = self.sh.client().await;
        let call = format!("SELECT {}($1, $2, $3, $4, $5, $6)", f.name);
        let id = conn_id(&c);
        let known = FUNCS.lock().unwrap().get(&id).is_some_and(|k| k.contains(&f.name));
        if !known {
            // made first (or found made: the `DO` block catches it, so a transaction this lands
            // in goes on), its call prepared, in one round trip
            self.trip().await;
            self.prepares += 1;
            self.stmts += 1;
            c.batch_execute(&f.create).await?;
            FUNCS.lock().unwrap().entry(id).or_default().insert(f.name.clone());
        }
        let st = c.prepare_typed_cached(&call, &TYPES).await?;
        self.trip().await;
        self.stmts += 1 + then.is_some() as u64 + begin as u64;
        // the records as read a set re-check compares, appended
        let filled = self.as_read.args(f);
        let groups: Vec<Group> = filled.as_ref().unwrap_or(&f.args).iter().enumerate().map(|(i, g)| Group(i, g.clone())).collect();
        let refs: Vec<&(dyn ToSql + Sync)> = groups.iter().map(|g| g as &(dyn ToSql + Sync)).collect();
        let client: &tokio_postgres::Client = &c;
        let r = match (then, begin) {
            (None, _) => client.query(&st, &refs).await,
            (Some(t), false) => {
                let (a, b) = futures_util::future::join(client.query(&st, &refs), client.batch_execute(t)).await;
                a.and_then(|rows| b.map(|_| rows))
            }
            (Some(t), true) => {
                let (z, a, b) = futures_util::future::join3(client.batch_execute(BEGIN_LANDING), client.query(&st, &refs), client.batch_execute(t)).await;
                z.and(a).and_then(|rows| b.map(|_| rows))
            }
        };
        // committed: the landing's own transaction, or `then`'s `COMMIT`
        let timed = self.timed;
        let mut waits = Vec::new();
        let r = r.map(|rows| {
            if f.bells {
                let mut bells: Vec<String> = if timed {
                    // read without a panic whatever it holds: a fault here is the observer's
                    rows.first().and_then(|row| row.try_get::<_, Option<Vec<Option<String>>>>(0).ok().flatten()).unwrap_or_default().into_iter().flatten().collect()
                } else {
                    rows.first().and_then(|row| row.get::<_, Option<Vec<String>>>(0)).unwrap_or_default()
                };
                if timed {
                    if let Some(i) = bells.iter().position(|b| b == "#waits") {
                        waits.extend(bells.drain(i..).skip(1).filter_map(|w| mithaq_runtime::observe::lock_wait(&w)));
                    }
                }
                ring(client, bells);
            }
        });
        self.waits.extend(waits);
        // a function made inside a transaction that did not commit is gone: made again next time
        if r.is_err() {
            c.statement_cache.remove(&call, &TYPES);
            if let Some(k) = FUNCS.lock().unwrap().get_mut(&id) {
                k.remove(&f.name);
            }
        }
        r
    }

    /// A statement alone, through the simple protocol, in one round trip (`ROLLBACK`, `COMMIT`).
    pub async fn exec(&mut self, sql: &str) -> DbResult<()> {
        // a landing sent as its text: the records as read in it
        let filled = self.as_read.sql(sql);
        let sql = filled.as_deref().unwrap_or(sql);
        self.trip().await;
        self.stmts += 1 + sql.ends_with("\nCOMMIT") as u64;
        let _t = self.turn().await;
        let c = self.sh.client().await;
        c.batch_execute(sql).await
    }
}

/// The transaction a keyed landing outside one opens (its answers row then stored in it).
pub const BEGIN_LANDING: &str = "BEGIN";

/// The bells a landing answered, rung once its commit succeeded: on the same connection, in a
/// transaction of their own, `synchronous_commit` off, sent and not waited for (the request's
/// answer does not wait on it; the connection answers it in order, and its answer is dropped).
fn ring(client: &tokio_postgres::Client, bells: Vec<String>) {
    let sql = ring_sql(&bells);
    if sql.is_empty() {
        return;
    }
    // the first poll queues the batch on the connection; the future is then dropped
    use futures_util::FutureExt;
    let _ = client.batch_execute(&sql).now_or_never();
}

/// The bell's transaction: `BEGIN; SET LOCAL synchronous_commit = off; SELECT pg_notify(..); .. COMMIT;`.
pub fn ring_sql(bells: &[String]) -> String {
    if bells.len() < 2 {
        return String::new();
    }
    let notes: Vec<String> = bells.chunks(2).filter(|p| p.len() == 2).map(|p| format!("SELECT pg_notify({}, {});", crate::sql::quote(&p[0]), crate::sql::quote(&p[1]))).collect();
    format!("BEGIN; SET LOCAL synchronous_commit = off; {} COMMIT;", notes.join(" "))
}

/// A landing as a generated plpgsql function: its name (from its body, so one shape is one
/// function on every connection), the statement that creates it, and its call's six arrays.
#[derive(Clone, Debug)]
pub struct LandingFn {
    pub name: String,
    pub create: String,
    pub args: [Vec<P>; 6],
    /// The call as shown, with its values.
    pub shown: String,
    /// It answers the bells to ring once it has committed.
    pub bells: bool,
}

impl LandingFn {
    /// `declare`: the variables (`r1 users%ROWTYPE; ..`); `body`: the statements, values in them.
    pub fn new(declare: &str, body: &str) -> Result<LandingFn, String> {
        use sha2::Digest;
        let s = shape(body)?;
        let (text, args) = s.in_function();
        let sig = GROUPS.iter().map(|(n, t)| format!("{n} {t}")).collect::<Vec<_>>().join(", ");
        let h = sha2::Sha256::digest(format!("{declare}\n{text}").as_bytes());
        let name = format!("land_{}", h.iter().take(12).map(|x| format!("{x:02x}")).collect::<String>());
        let decl = if declare.is_empty() { String::new() } else { format!("DECLARE {declare} ") };
        // made by another connection meanwhile, it is the same function (named by its body): the
        // error is caught in its own block, so a transaction it is sent in goes on a landing that
        // rings bells answers them (`sql::BELLS`), for `ring`
        let bells = declare.contains(crate::sql::BELLS);
        let (returns, answer) = if bells { ("text[]", format!("\n  RETURN {};", crate::sql::BELLS)) } else { ("void", String::new()) };
        let create = format!("DO $c$ BEGIN CREATE FUNCTION {name}({sig}) RETURNS {returns} LANGUAGE plpgsql AS $f$ {decl}BEGIN\n  {text}{answer}\nEND $f$; EXCEPTION WHEN duplicate_function OR unique_violation THEN NULL; END $c$");
        let shown_args: Vec<String> = GROUPS
            .iter()
            .zip(&args)
            .filter(|(_, a)| !a.is_empty())
            .map(|((n, _), a)| format!("{n} = {{{}}}", a.iter().map(|p| match p {
                P::Null => "NULL".into(),
                P::Uuid(b) => decode(&Type::UUID, b).map(|v| array_text(&v)).unwrap_or_default(),
                P::Ts(us) => crate::conn::show_instant(*us + PG_EPOCH_US),
                P::Date(d) => format!("day {d}"),
                P::I8(i) => i.to_string(),
                P::Text(t) => array_text(&Value::Text(t.clone())),
                P::Bool(b) => b.to_string(),
                P::Arr(_) => "?".into(),
            }).collect::<Vec<_>>().join(",")))
            .collect();
        let shown = format!("SELECT {name}(..)  -- {}", shown_args.join("; "));
        Ok(LandingFn { name, create, args, shown, bells })
    }
}

impl LandingFn {
    /// The landing as `psql` can run it again: its function made, then called with its six arrays
    /// as literals.
    pub fn replay(&self) -> String {
        let lit = |p: &P| -> String {
            match p {
                P::Null => "NULL".into(),
                P::Uuid(b) => decode(&Type::UUID, b).map(|v| crate::sql::quote(&array_text(&v).trim_matches('"').to_string())).unwrap_or("NULL".into()),
                P::Ts(us) => crate::sql::quote(show_instant(*us + PG_EPOCH_US).trim_matches('"')),
                P::Date(d) => format!("(DATE '2000-01-01' + {d})"),
                P::I8(i) => i.to_string(),
                P::Text(t) => crate::sql::quote(t),
                P::Bool(b) => b.to_string(),
                P::Arr(_) => "NULL".into(),
            }
        };
        let arrays: Vec<String> = GROUPS.iter().zip(&self.args).map(|((_, t), a)| format!("ARRAY[{}]::{t}", a.iter().map(lit).collect::<Vec<_>>().join(", "))).collect();
        format!("{};\nSELECT {}({});", self.create, self.name, arrays.join(", "))
    }
}

pub fn show_instant(us: i64) -> String {
    let days = us.div_euclid(DAY_US);
    let r = us.rem_euclid(DAY_US);
    // civil from days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("\"{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}.{:06}+00\"", r / 3_600_000_000, r / 60_000_000 % 60, r / 1_000_000 % 60, r % 1_000_000)
}

/// A request takes one alone (`take`, the exclusive checkout), or many requests share a few
/// (`shared`): "tokio-postgres + deadpool-postgres + sharing + pipelining".
#[derive(Clone)]
pub struct Pool {
    pool: deadpool_postgres::Pool,
    rtt: Duration,
}

impl Pool {
    pub fn new(url: &str, rtt: Duration) -> Pool {
        let max = std::env::var("MITHAQ_POOL_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(25);
        Pool { pool: deadpool(url, max), rtt }
    }
    pub async fn warm(&self) {
        let max = self.pool.status().max_size;
        let got = join_all((0..max).map(|_| self.pool.get())).await;
        drop(got);
    }
    /// A connection alone (the exclusive checkout); given back when the `Conn` is dropped.
    pub async fn take(&self) -> Conn {
        Conn::from_pool(self.pool.clone(), self.rtt).await
    }
    pub fn give(&self, c: Conn) {
        drop(c)
    }
    /// `k` connections, each to be shared by many requests (`Conn::share`).
    pub async fn shared(&self, k: usize) -> Vec<Conn> {
        let mut out = Vec::with_capacity(k);
        for _ in 0..k {
            out.push(self.take().await);
        }
        out
    }
    pub fn status(&self) -> (usize, usize) {
        let s = self.pool.status();
        (s.size, s.available)
    }

    pub(crate) async fn get_client(&self) -> Result<deadpool_postgres::Object, String> {
        self.pool.get().await.map_err(|e| format!("pool checkout failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_typed_parameters() {
        let s = shape("SELECT s.\"id\" FROM t s WHERE s.\"id\" = '00000001-0000-4000-8000-000000000001'::uuid AND s.\"n\" = 3 AND s.\"at\" < '2027-01-15 08:00:00.000001+00'::timestamptz AND s.\"k\" = 'it''s' AND s.\"x\" IS NULL AND s.\"y\" = NULL::uuid LIMIT 1").unwrap();
        assert_eq!(s.text(), "SELECT s.\"id\" FROM t s WHERE s.\"id\" = $1::uuid AND s.\"n\" = $2 AND s.\"at\" < $3::timestamptz AND s.\"k\" = $4 AND s.\"x\" IS NULL AND s.\"y\" = $5::uuid LIMIT $6");
        assert_eq!(s.params[0].v, P::Uuid([0, 0, 0, 1, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0, 1]));
        assert_eq!(s.params[1].v, P::I8(3));
        assert_eq!(s.params[2].v, P::Ts(1_800_000_000_000_001 - PG_EPOCH_US));
        assert_eq!(s.params[3].v, P::Text("it's".into()));
        assert_eq!(s.params[4], Param { ty: PT::Uuid, v: P::Null, raw: None });
    }

    #[test]
    fn messages_intervals_and_selected_ones_stay() {
        let s = shape("IF x THEN RAISE EXCEPTION 'recheck:a 1'; END IF; PERFORM 1 FROM t WHERE \"a1\" = (interval '1 microsecond' * 5) AND r1.\"b\" = true").unwrap();
        assert_eq!(s.text(), "IF x THEN RAISE EXCEPTION 'recheck:a 1'; END IF; PERFORM 1 FROM t WHERE \"a1\" = (interval '1 microsecond' * $1) AND r1.\"b\" = true");
    }

    #[test]
    fn arrays_and_days() {
        let s = shape("x = ANY('{a,\"b c\",NULL}'::text[]) AND d = '2000-02-29'::date AND u = ANY('{}'::uuid[])").unwrap();
        assert_eq!(s.params[0].v, P::Arr(vec![P::Text("a".into()), P::Text("b c".into()), P::Null]));
        assert_eq!(s.params[1].v, P::Date(59));
        assert_eq!(s.params[2].v, P::Arr(vec![]));
        let (body, groups) = s.in_function();
        assert_eq!(body, "x = ANY(_t[1]::text[]) AND d = _d[1]::date AND u = ANY(_t[2]::uuid[])");
        assert_eq!(groups[4], vec![P::Text("{a,\"b c\",NULL}".into()), P::Text("{}".into())]);
    }

    #[test]
    fn instants_round_trip() {
        assert_eq!(parse_instant("1970-01-01 00:00:00.000000+00").unwrap(), 0);
        assert_eq!(parse_instant("1969-12-31 23:59:59.999999+00").unwrap(), -1);
        assert_eq!(parse_instant("2027-01-15 08:00:00+00").unwrap(), 1_800_000_000_000_000);
    }
}

/// A landing's function timed: the same statements, each lock it takes timed (`clock_timestamp`
/// around it) and named by its key as the landing computes it, answered as
/// `<mode>\t<microseconds>\t<key>` after the bells (`#waits` between). Sent in place of the plain
/// one only where an observer is named (`Conn::observe`); made once per shape (`land_<hash>_t`).
/// (store conformance) A landing function's statements, in order: one per line of its body (the
/// generator writes each top-level statement on its own line, `sql::landing`).
pub fn landing_statements(create: &str) -> Vec<String> {
    let Some(head_end) = create.find("$f$ ").map(|i| i + 4) else { return vec![] };
    let Some(begin) = create[head_end..].find("BEGIN\n  ").map(|i| head_end + i) else { return vec![] };
    let Some(end) = create.rfind("\nEND $f$") else { return vec![] };
    create[begin + "BEGIN\n  ".len()..end].split("\n  ").map(String::from).collect()
}

/// `f` held after its statement `i` (0: before the first; the number of statements: after the last,
/// before its commit) on the shared advisory key `k`: a copy named apart (`<name>_p<i>_<k>`), its
/// statements otherwise the same, called with the same values.
pub fn paused(f: &LandingFn, i: usize, k: i64) -> Option<LandingFn> {
    let head_end = f.create.find("$f$ ")? + 4;
    let begin = head_end + f.create[head_end..].find("BEGIN\n  ")?;
    let end = f.create.rfind("\nEND $f$")?;
    let mut lines: Vec<String> = landing_statements(&f.create);
    let hold = format!("PERFORM pg_advisory_xact_lock_shared({k}::int8);");
    let last = lines.iter().position(|l| l.starts_with("RETURN ")).unwrap_or(lines.len());
    lines.insert(i.min(last), hold);
    let name = format!("{}_p{i}_{k}", f.name);
    let head = f.create[..head_end].replacen(&format!("FUNCTION {}(", f.name), &format!("FUNCTION {name}("), 1);
    let create = format!("{head}{}BEGIN\n  {}\nEND $f${}", &f.create[head_end..begin], lines.join("\n  "), &f.create[end + "\nEND $f$".len()..]);
    Some(LandingFn { name, create, args: f.args.clone(), shown: f.shown.clone(), bells: f.bells })
}

pub fn timed(f: &LandingFn) -> LandingFn {
    static MADE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Option<(String, String)>>>> = std::sync::LazyLock::new(Default::default);
    let made = MADE.lock().unwrap().get(&f.name).cloned();
    let made = made.unwrap_or_else(|| {
        let t = timed_create(&f.create, &f.name, f.bells).map(|c| (format!("{}_t", f.name), c));
        MADE.lock().unwrap().insert(f.name.clone(), t.clone());
        t
    });
    match made {
        Some((name, create)) => LandingFn { name, create, args: f.args.clone(), shown: f.shown.clone(), bells: true },
        None => f.clone(),
    }
}

/// The end of the parenthesis opened just before `s` (`s` starts inside it): its index in `s`.
fn close_of(s: &str) -> Option<usize> {
    let (mut depth, mut quoted) = (1i32, false);
    for (i, c) in s.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '(' | '[' if !quoted => depth += 1,
            ')' | ']' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `s` split at `sep` where no parenthesis or quote is open.
fn split_top<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    let (mut out, mut depth, mut quoted, mut from) = (Vec::new(), 0i32, false, 0);
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\'' => quoted = !quoted,
            b'(' | b'[' if !quoted => depth += 1,
            b')' | b']' if !quoted => depth -= 1,
            _ if !quoted && depth == 0 && s[i..].starts_with(sep) => {
                out.push(&s[from..i]);
                i += sep.len();
                from = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[from..]);
    out
}

fn key_name(x: &str) -> String {
    let x = x.trim();
    if let Some(r) = x.strip_prefix("hashtext(") {
        if close_of(r) == Some(r.len() - 1) {
            return format!("({})::text", &r[..r.len() - 1]);
        }
    }
    if let Some((test, h)) = x.strip_prefix("CASE WHEN ").and_then(|r| r.strip_suffix(" END")).and_then(|r| r.split_once(" THEN ")) {
        if let Some(r) = h.strip_prefix("hashtext(").filter(|r| close_of(r) == Some(r.len() - 1)) {
            return format!("(CASE WHEN {test} THEN ({})::text END)", &r[..r.len() - 1]);
        }
    }
    format!("({x})::text")
}

const WAITED: &str = "(extract(epoch FROM clock_timestamp() - _w) * 1000000)::int8::text";

fn note(mode: &str, key: &str) -> String {
    // a key with no value takes no lock (the lock functions are strict): not listed
    format!("IF ({key}) IS NOT NULL THEN _lw := _lw || ({mode} || E'\\t' || {WAITED} || E'\\t' || {key}); END IF;")
}

fn timed_line(l: &str) -> String {
    const ONE: &str = "FOR _k, _s IN SELECT DISTINCT x, s FROM (";
    const ONE_END: &str = ") z(x, s) ORDER BY x, s LOOP IF _s THEN PERFORM pg_advisory_xact_lock_shared(_k); ELSE PERFORM pg_advisory_xact_lock(_k); END IF; END LOOP;";
    if let Some(parts) = l.strip_prefix(ONE).and_then(|r| r.strip_suffix(ONE_END)) {
        // each part named: `unnest(ARRAY[h..])` beside `unnest(ARRAY[names..])`; `SELECT h, s FROM ..` with `, name`
        let named: Option<Vec<String>> = split_top(parts, " UNION ALL ")
            .into_iter()
            .map(|p| {
                if let Some(r) = p.strip_prefix("SELECT unnest(ARRAY[") {
                    let end = close_of(r)?;
                    let elems = split_top(&r[..end], ", ");
                    let rest = r[end + 1..].strip_prefix(")")?;
                    let names: Vec<String> = elems.iter().map(|e| key_name(e)).collect();
                    return Some(format!("SELECT u.x, b.s, u.l FROM unnest(ARRAY[{}], ARRAY[{}]::text[]) u(x, l) CROSS JOIN (SELECT {}) b(s)", elems.join(", "), names.join(", "), rest.trim_start_matches(',').trim()));
                }
                let r = p.strip_prefix("SELECT ")?;
                let cols = split_top(r, ", ");
                let (x, rest) = (cols.first()?, &r[cols.first()?.len() + 2..]);
                let (s, tail) = match rest.find(' ') {
                    Some(i) => (&rest[..i], &rest[i..]),
                    None => (rest, ""),
                };
                Some(format!("SELECT {x}, {s}, {}{tail}", key_name(x)))
            })
            .collect();
        if let Some(named) = named {
            return format!(
                "FOR _k, _s, _l IN SELECT DISTINCT ON (x, s) x, s, l FROM ({}) z(x, s, l) ORDER BY x, s LOOP _w := clock_timestamp(); IF _s THEN PERFORM pg_advisory_xact_lock_shared(_k); ELSE PERFORM pg_advisory_xact_lock(_k); END IF; {} END LOOP;",
                named.into_iter().map(|p| format!("({p})")).collect::<Vec<_>>().join(" UNION ALL "),
                note("CASE WHEN _s THEN 'shared' ELSE 'exclusive' END", "_l")
            );
        }
        return l.to_string();
    }
    // A key per record of a selection, sorted before locking (a guarantee's clause):
    // each record's key, in the keys' order
    if let Some(r) = l.strip_prefix("FOR _k IN SELECT DISTINCT hashtext(").and_then(|r| r.strip_suffix(" ORDER BY ck LOOP PERFORM pg_advisory_xact_lock(_k); END LOOP;")) {
        if let Some(end) = close_of(r) {
            if let Some(from) = r[end + 1..].strip_prefix(" AS ck FROM ") {
                let x = &r[..end];
                return format!("FOR _l IN SELECT z.l FROM (SELECT DISTINCT ({x})::text AS l, hashtext({x}) AS ck FROM {from}) z ORDER BY z.ck LOOP _w := clock_timestamp(); PERFORM pg_advisory_xact_lock(hashtext(_l)); {} END LOOP;", note("'exclusive'", "_l"));
            }
        }
    }
    for (f, mode) in [("pg_advisory_xact_lock_shared", "'shared'"), ("pg_advisory_xact_lock", "'exclusive'")] {
        // several keys of one mode, in order
        let many = format!("FOR _k IN SELECT DISTINCT x FROM unnest(ARRAY[");
        let many_end = format!("]) x ORDER BY x LOOP PERFORM {f}(_k); END LOOP;");
        if let Some(elems) = l.strip_prefix(&many).and_then(|r| r.strip_suffix(&many_end)) {
            if close_of(elems).is_none() {
                let elems = split_top(elems, ", ");
                let names: Vec<String> = elems.iter().map(|e| key_name(e)).collect();
                return format!(
                    "FOR _k, _l IN SELECT DISTINCT ON (x) x, l FROM unnest(ARRAY[{}], ARRAY[{}]::text[]) z(x, l) ORDER BY x LOOP _w := clock_timestamp(); PERFORM {f}(_k); {} END LOOP;",
                    elems.join(", "),
                    names.join(", "),
                    note(mode, "_l")
                );
            }
        }
        if let Some(r) = l.strip_prefix(&format!("PERFORM {f}(")) {
            let Some(end) = close_of(r) else { return l.to_string() };
            let (x, rest) = (&r[..end], &r[end + 1..]);
            if rest == ";" {
                return format!("_w := clock_timestamp(); {l} {}", note(mode, &key_name(x)));
            }
            // a key per record of a selection: each record's key, in the statement's order
            if let (Some(from), Some(h)) = (rest.strip_prefix(" FROM ").and_then(|t| t.strip_suffix(';')), x.strip_prefix("hashtext(").filter(|h| close_of(h) == Some(h.len() - 1))) {
                return format!("FOR _l IN SELECT ({})::text FROM {from} LOOP _w := clock_timestamp(); PERFORM {f}(hashtext(_l)); {} END LOOP;", &h[..h.len() - 1], note(mode, "_l"));
            }
            return l.to_string();
        }
    }
    // a row lock, or a write (its rows' locks): named by its table and the values in its test
    let row = l.strip_prefix("PERFORM 1 FROM ").and_then(|r| {
        let m = ["FOR NO KEY UPDATE;", "FOR UPDATE;", "FOR SHARE;", "FOR KEY SHARE;"].into_iter().find(|m| r.ends_with(m))?;
        Some((r.split(' ').next()?, m.trim_end_matches(';').to_lowercase()))
    });
    let write = || -> Option<(&str, String)> {
        let r = l.strip_prefix("UPDATE ").or_else(|| l.strip_prefix("DELETE FROM "))?;
        Some((r.split(' ').next()?, "write".into()))
    };
    if let Some((table, mode)) = row.or_else(write) {
        let refs: Vec<String> = {
            let mut v = Vec::new();
            let b = l.as_bytes();
            let mut i = 0;
            while i + 3 < b.len() {
                if b[i] == b'_' && b[i + 1].is_ascii_lowercase() && b[i + 2] == b'[' && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) {
                    if let Some(e) = l[i + 3..].find(']') {
                        let r = &l[i..i + 3 + e + 1];
                        if r[3..r.len() - 1].bytes().all(|c| c.is_ascii_digit()) && !v.contains(&format!("({r})::text")) {
                            v.push(format!("({r})::text"));
                        }
                        i += 3 + e;
                        continue;
                    }
                }
                i += 1;
            }
            v
        };
        let key = if refs.is_empty() { format!("'{table}'") } else { format!("'{table} ' || concat_ws(',', {})", refs.join(", ")) };
        return format!("_w := clock_timestamp(); {l} {}", note(&format!("'{mode}'"), &key));
    }
    l.to_string()
}

fn timed_create(create: &str, name: &str, bells: bool) -> Option<String> {
    let head_end = create.find("$f$ ")? + 4;
    let begin = head_end + create[head_end..].find("BEGIN\n  ")?;
    let end = create.rfind("\nEND $f$")?;
    let decl = &create[head_end..begin];
    let vars = "_w timestamptz; _lw text[] := '{}'; _l text; ";
    let decl = match decl.strip_prefix("DECLARE ") {
        Some(d) => format!("DECLARE {vars}{d}"),
        None => format!("DECLARE {vars}"),
    };
    let head = create[..head_end].replacen(&format!("FUNCTION {name}("), &format!("FUNCTION {name}_t("), 1).replacen("RETURNS void", "RETURNS text[]", 1);
    let ret_bells = format!("RETURN {};", crate::sql::BELLS);
    let mut lines: Vec<String> = create[begin + "BEGIN\n  ".len()..end]
        .split("\n  ")
        .map(|l| if l == ret_bells { format!("RETURN {} || ARRAY['#waits'] || _lw;", crate::sql::BELLS) } else { timed_line(l) })
        .collect();
    if !bells {
        lines.push("RETURN ARRAY['#waits'] || _lw;".into());
    }
    Some(format!("{head}{decl}BEGIN\n  {}\nEND $f${}", lines.join("\n  "), &create[end + "\nEND $f$".len()..]))
}
