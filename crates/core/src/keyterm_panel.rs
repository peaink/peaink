//! The key-term panel under the pill (item 567, owner 2026-12-12): every keyterm a person's dictation
//! uses, sortable, with add, change and remove in place, the count against the cap, and a choice of
//! which term to drop when the list is full. This is the panel's logic, the same on every system;
//! each shell draws it natively (the Mac: AppKit in a single-use helper process, so the memory is
//! held only while the panel is open).
//!
//! WHAT IT LISTS. The effective list, as the dictation reads it ([`crate::layers::keyterm_lists`]):
//! `keyterms-common.toml` and `keyterms.toml` are editable; the generated contacts list, the built-in
//! entries, drop-ins and this computer's overlays are shown read-only, so the count shown is the count
//! the cap is checked against. A term listed twice is shown once, from the layer that wins.
//!
//! HOW A CHANGE IS SAVED. [`Panel::plan`] turns one [`Edit`] into the new text of each file it touches
//! and checks the result against every layer (the parser, duplicates, both caps) before anything is
//! written; [`Panel::save`] refuses when a file changed on disk since the panel read it (another
//! editor, a pull), writes each file through a temporary file and a rename, and reads the lists again.
//! The dictation reads the files at its next use (`kept`: path, size and time), so a save takes effect
//! at once. The shell then commits the files as the Snippets app's Keyterms view does
//! ([`crate::add::commit_edited_files`]: `chore(keyterms): …` with an `Edited-By:` trailer, pushed).
//!
//! LIVE SEARCH (item 644, owner 2026-12-15). What is typed in the add field narrows the table, on every
//! keystroke, to the listed terms it matches ([`Session::set_query`], [`match_of`]): the typed text at a
//! term's start or in its middle, compared folded ([`keyterms::fold`]: case, accents, spaces and
//! punctuation ignored; Chinese and other scripts compared as written), and the terms that sound like
//! it ([`keyterms::Likeness`] at [`keyterms::TWIN`], the bar at which two listed terms are twins). The
//! status line names a duplicate or a sound-alike before it is added: sound-alike twins are the
//! measured risk as the list nears [`MAX_KEYTERMS`].
//!
//! THE KIND MENU FILTERS. The add row's kind menu ([`ADD_KINDS`]) sets the
//! kind of the next term added and also narrows the table to that kind ([`Session::set_add_kind`]):
//! Name, Term or Email shows only those, Auto shows all. It combines with the live search (both apply);
//! the header keeps the totals and the status line says how many are shown. A duplicate or sound-alike
//! of another kind is still named, with where it is.
//!
//! A FULL LIST. Adding a name or term when the list holds [`MAX_KEYTERMS`] is refused with
//! [`Refusal::Full`]; the shell asks which term to drop and sends [`Edit::Replace`], which removes
//! that one and adds the new one in one save.

use crate::keyterms::{self, Keyterm, Kind, MAX_EMAIL_KEYTERMS, MAX_KEYTERMS};
use crate::layers::{self, Resolved};
use std::path::{Path, PathBuf};

/// Where a row comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// `keyterms-common.toml`: editable.
    Common,
    /// The person's own `keyterms.toml`: editable, where a new term goes.
    Own,
    /// The generated contacts list: read-only.
    Contacts,
    /// The built-in entries: read-only.
    BuiltIn,
    /// A drop-in, this computer's overlay or the local file: read-only (edited by hand).
    Other,
}

impl Source {
    /// The short label the panel shows.
    pub fn label(self) -> &'static str {
        match self {
            Source::Common => "common",
            Source::Own => "mine",
            Source::Contacts => "contacts",
            Source::BuiltIn => "built-in",
            Source::Other => "other",
        }
    }
    pub fn editable(self) -> bool {
        matches!(self, Source::Common | Source::Own)
    }
}

/// The label of a kind.
pub fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Name => "name",
        Kind::Email => "email",
        Kind::Term => "term",
    }
}

/// A kind from its label.
pub fn kind_from(s: &str) -> Option<Kind> {
    match s {
        "name" => Some(Kind::Name),
        "email" => Some(Kind::Email),
        "term" => Some(Kind::Term),
        _ => None,
    }
}

/// One keyterm as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub term: String,
    pub kind: Kind,
    pub source: Source,
    /// The file it is in (None: built-in).
    pub file: Option<PathBuf>,
    /// How many times it reached the delivered text (the shell's ledger; 0 when it has none).
    pub uses: u64,
}

impl Row {
    pub fn editable(&self) -> bool {
        self.source.editable()
    }
}

/// What the panel can sort by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Term,
    Kind,
    Source,
    Uses,
}

impl SortBy {
    pub fn from_key(s: &str) -> Option<SortBy> {
        match s {
            "term" => Some(SortBy::Term),
            "kind" => Some(SortBy::Kind),
            "source" => Some(SortBy::Source),
            "uses" => Some(SortBy::Uses),
            _ => None,
        }
    }
}

/// One change the person makes. `row` is an index into [`Panel::rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// A new term, into the person's own file. No kind: guessed ([`keyterms::guess_kind`]).
    Add { term: String, kind: Option<Kind> },
    /// A row's term or kind changed in place, in its own file.
    Change { row: usize, term: String, kind: Kind },
    Remove { row: usize },
    /// The list is full: `drop` goes, the new term comes, in one save.
    Replace { drop: usize, term: String, kind: Option<Kind> },
}

/// Why a change was not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Adding would pass the cap: ask which term to drop ([`Edit::Replace`]).
    Full { count: usize, cap: usize, email: bool },
    /// The row is not in an editable file.
    ReadOnly(String),
    /// The term is listed already (where).
    Duplicate(String),
    /// The parser or a cap refused the new lists.
    Invalid(Vec<String>),
    /// A file changed on disk since the panel read it: read again, then redo the change.
    Conflict(String),
    /// Nothing to do (an empty term, a change to the same text, a row that is gone).
    Nothing,
}

impl Refusal {
    /// One line for the panel's status.
    pub fn message(&self) -> String {
        match self {
            Refusal::Full { count, cap, email } => format!("{count} of {cap} {}: choose one to drop", if *email { "email addresses" } else { "names and terms" }),
            Refusal::ReadOnly(m) | Refusal::Duplicate(m) | Refusal::Conflict(m) => m.clone(),
            Refusal::Invalid(e) => e.join("; "),
            Refusal::Nothing => "nothing changed".into(),
        }
    }
}

/// The checked new content of each file a change touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub writes: Vec<(PathBuf, String)>,
    /// The commit subject (`chore(keyterms): add X`), as the Snippets app's Keyterms view writes it.
    pub subject: String,
}

/// The panel's state: the rows, the files it may write and what they held when read.
pub struct Panel {
    r: Resolved,
    pub rows: Vec<Row>,
    /// Each editable file and the SHA-256 of what it held when read (None: absent).
    digests: Vec<(PathBuf, Option<String>)>,
    /// The lists do not load (the panel shows these and saves nothing).
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
}

/// The source of a layer's origin.
fn source_of(origin: &str, r: &Resolved) -> (Source, Option<PathBuf>) {
    if origin == layers::BUILTIN_ORIGIN {
        return (Source::BuiltIn, None);
    }
    let p = PathBuf::from(origin);
    if Some(&p) == common_file(r).as_ref() {
        (Source::Common, Some(p))
    } else if p == r.own_file {
        (Source::Own, Some(p))
    } else if Some(&p) == r.contacts.as_ref() {
        (Source::Contacts, Some(p))
    } else {
        (Source::Other, Some(p))
    }
}

/// `keyterms-common.toml` (the first of the person's files for keyterms).
fn common_file(r: &Resolved) -> Option<PathBuf> {
    r.files.first().filter(|f| **f != r.own_file).cloned()
}

fn digest(p: &Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| crate::custom_spelling::sha256_hex(&b))
}

/// A file's keyterms with what the panel keeps around them: the header comments and a `remove` list.
struct FileDoc {
    header: String,
    remove: Option<String>,
    list: Vec<Keyterm>,
}

const NEW_HEADER: &str = "# keyterms.toml -- keyterms for contextual biasing (dictation-core src/keyterms.rs).\n";

fn read_doc(p: &Path) -> Result<FileDoc, String> {
    let text = match std::fs::read_to_string(p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileDoc { header: NEW_HEADER.into(), remove: None, list: Vec::new() }),
        Err(e) => return Err(format!("{}: {e}", p.display())),
    };
    let mut table: toml::Table = toml::from_str(&text).map_err(|e| format!("{}: {}", p.display(), e.message()))?;
    let remove = match table.remove("remove") {
        Some(v @ toml::Value::Array(_)) => Some(format!("remove = {v}\n")),
        Some(_) => return Err(format!("{}: remove must be a list", p.display())),
        None => None,
    };
    if let Some(k) = table.keys().find(|k| !["schema", "keyterm"].contains(&k.as_str())) {
        return Err(format!("{}: has {k:?}, which the panel does not keep: edit this file by hand", p.display()));
    }
    let list = keyterms::parse(&toml::to_string(&table).unwrap_or_default()).map_err(|e| format!("{}: {}", p.display(), e.join("; ")))?;
    Ok(FileDoc { header: keyterms::header_of(&text), remove, list })
}

fn render_doc(d: &FileDoc) -> String {
    let text = keyterms::render(&d.header, &d.list);
    match &d.remove {
        Some(r) => text.replacen("schema = 1\n", &format!("schema = 1\n{r}"), 1),
        None => text,
    }
}

fn short(list: &[String]) -> String {
    let mut s = list.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if list.len() > 3 {
        s.push_str(&format!(" +{}", list.len() - 3));
    }
    s
}

impl Panel {
    /// Reads the lists of `r`. `uses` gives a term's count from the shell's ledger (by folded term).
    pub fn load(r: Resolved, uses: &dyn Fn(&str) -> u64) -> Panel {
        let mut p = Panel { r, rows: Vec::new(), digests: Vec::new(), problems: Vec::new(), warnings: Vec::new() };
        p.reload(uses);
        p
    }

    /// Reads the files again (after a save, or a conflict).
    pub fn reload(&mut self, uses: &dyn Fn(&str) -> u64) {
        self.rows.clear();
        self.problems.clear();
        self.warnings.clear();
        let editable: Vec<PathBuf> = common_file(&self.r).into_iter().chain([self.r.own_file.clone()]).collect();
        self.digests = editable.iter().map(|f| (f.clone(), digest(f))).collect();
        let (lists, warnings) = match layers::keyterm_lists(&self.r, false) {
            Ok(x) => x,
            Err(e) => {
                self.problems = e;
                return;
            }
        };
        self.warnings = warnings;
        let mut seen = std::collections::HashSet::new();
        for (origin, list) in &lists {
            // A host overlay's origin is "<path> [keyterms]".
            let (source, file) = source_of(origin.strip_suffix(" [keyterms]").unwrap_or(origin), &self.r);
            for k in list {
                let f = keyterms::fold(&k.term);
                if seen.insert(f.clone()) {
                    self.rows.push(Row { term: k.term.clone(), kind: k.kind, source, file: file.clone(), uses: uses(&f) });
                }
            }
        }
        if let Err(e) = keyterms::union(&lists) {
            self.warnings.extend(e);
        }
    }

    /// Names and terms in the effective list (what the cap counts).
    pub fn names_terms(&self) -> usize {
        self.rows.iter().filter(|r| r.kind != Kind::Email).count()
    }

    pub fn emails(&self) -> usize {
        self.rows.iter().filter(|r| r.kind == Kind::Email).count()
    }

    /// The count line: "300 of 300 names and terms · 12 email addresses".
    pub fn count_line(&self) -> String {
        let e = self.emails();
        let mut s = format!("{} of {MAX_KEYTERMS} names and terms", self.names_terms());
        if e > 0 {
            s.push_str(&format!(" · {e} email address{}", if e == 1 { "" } else { "es" }));
        }
        s
    }

    pub fn full(&self) -> bool {
        self.names_terms() >= MAX_KEYTERMS
    }

    /// The rows' order for a sort (stable; ties by term).
    pub fn order(&self, by: SortBy, ascending: bool) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..self.rows.len()).collect();
        let key = |i: &usize| keyterms::fold(&self.rows[*i].term);
        idx.sort_by(|a, b| {
            let (x, y) = (&self.rows[*a], &self.rows[*b]);
            let o = match by {
                SortBy::Term => std::cmp::Ordering::Equal,
                SortBy::Kind => kind_label(x.kind).cmp(kind_label(y.kind)),
                SortBy::Source => x.source.cmp(&y.source),
                SortBy::Uses => x.uses.cmp(&y.uses),
            };
            let o = o.then_with(|| key(a).cmp(&key(b))).then_with(|| x.term.cmp(&y.term));
            if ascending { o } else { o.reverse() }
        });
        idx
    }

    /// Where a term already is (another row than `except`), for a duplicate refusal.
    fn listed(&self, term: &str, except: Option<usize>) -> Option<&Row> {
        self.rows.iter().enumerate().find(|(i, r)| Some(*i) != except && keyterms::same_term(&r.term, term)).map(|(_, r)| r)
    }

    fn editable_row(&self, i: usize) -> Result<&Row, Refusal> {
        let r = self.rows.get(i).ok_or(Refusal::Nothing)?;
        if !r.editable() {
            return Err(Refusal::ReadOnly(format!("{:?} is in the {} list, which the panel does not edit", r.term, r.source.label())));
        }
        Ok(r)
    }

    /// The checked new content of the files `edit` touches; nothing is written.
    pub fn plan(&self, edit: &Edit) -> Result<Plan, Refusal> {
        if !self.problems.is_empty() {
            return Err(Refusal::Invalid(self.problems.clone()));
        }
        let mut docs: Vec<(PathBuf, FileDoc)> = Vec::new();
        let doc = |p: &Path, docs: &mut Vec<(PathBuf, FileDoc)>| -> Result<usize, Refusal> {
            if let Some(i) = docs.iter().position(|(q, _)| q == p) {
                return Ok(i);
            }
            docs.push((p.to_path_buf(), read_doc(p).map_err(|e| Refusal::Invalid(vec![e]))?));
            Ok(docs.len() - 1)
        };
        let new_term = |t: &str| -> Result<String, Refusal> {
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if t.is_empty() { Err(Refusal::Nothing) } else { Ok(t) }
        };
        let subject = match edit {
            Edit::Add { term, kind } | Edit::Replace { term, kind, .. } => {
                let term = new_term(term)?;
                let kind = kind.unwrap_or_else(|| keyterms::guess_kind(&term));
                let drop = if let Edit::Replace { drop, .. } = edit { Some(*drop) } else { None };
                if let Some(r) = self.listed(&term, drop) {
                    return Err(Refusal::Duplicate(format!("{:?} is listed already ({:?}, {})", term, r.term, r.source.label())));
                }
                let dropped = match drop {
                    Some(d) => {
                        let r = self.editable_row(d)?;
                        let i = doc(r.file.as_deref().unwrap_or(&self.r.own_file), &mut docs)?;
                        docs[i].1.list.retain(|k| !keyterms::same_term(&k.term, &r.term));
                        Some(r)
                    }
                    None => None,
                };
                let email = kind == Kind::Email;
                let (count, cap) = if email { (self.emails(), MAX_EMAIL_KEYTERMS) } else { (self.names_terms(), MAX_KEYTERMS) };
                let freed = dropped.is_some_and(|r| (r.kind == Kind::Email) == email);
                if count >= cap && !freed {
                    return Err(Refusal::Full { count, cap, email });
                }
                let i = doc(&self.r.own_file, &mut docs)?;
                docs[i].1.list.push(Keyterm { term: term.clone(), kind });
                match dropped {
                    Some(r) => format!("add {term}; remove {}", r.term),
                    None => format!("add {term}"),
                }
            }
            Edit::Change { row, term, kind } => {
                let r = self.editable_row(*row)?;
                let term = new_term(term)?;
                if term == r.term && *kind == r.kind {
                    return Err(Refusal::Nothing);
                }
                if let Some(o) = self.listed(&term, Some(*row)) {
                    return Err(Refusal::Duplicate(format!("{:?} is listed already ({:?}, {})", term, o.term, o.source.label())));
                }
                if (*kind == Kind::Email) != (r.kind == Kind::Email) {
                    let (count, cap) = if *kind == Kind::Email { (self.emails(), MAX_EMAIL_KEYTERMS) } else { (self.names_terms(), MAX_KEYTERMS) };
                    if count >= cap {
                        return Err(Refusal::Full { count, cap, email: *kind == Kind::Email });
                    }
                }
                let i = doc(r.file.as_deref().unwrap_or(&self.r.own_file), &mut docs)?;
                let Some(k) = docs[i].1.list.iter_mut().find(|k| keyterms::same_term(&k.term, &r.term)) else { return Err(Refusal::Conflict(format!("{:?} is no longer in its file: read again", r.term))) };
                k.term = term.clone();
                k.kind = *kind;
                if term == r.term { format!("{term} is a {}", kind_label(*kind)) } else { format!("change {} to {term}", r.term) }
            }
            Edit::Remove { row } => {
                let r = self.editable_row(*row)?;
                let i = doc(r.file.as_deref().unwrap_or(&self.r.own_file), &mut docs)?;
                let before = docs[i].1.list.len();
                docs[i].1.list.retain(|k| !keyterms::same_term(&k.term, &r.term));
                if docs[i].1.list.len() == before {
                    return Err(Refusal::Conflict(format!("{:?} is no longer in its file: read again", r.term)));
                }
                format!("remove {}", r.term)
            }
        };
        let writes: Vec<(PathBuf, String)> = docs.iter().map(|(p, d)| (p.clone(), render_doc(d))).collect();
        for (p, t) in &writes {
            // What is written must read back (the parser the dictation runs, the remove list kept).
            read_doc_text(p, t).map_err(|e| Refusal::Invalid(vec![e]))?;
        }
        let (lists, _) = layers::keyterm_lists_over(&self.r, false, &writes).map_err(Refusal::Invalid)?;
        keyterms::union(&lists).map_err(Refusal::Invalid)?;
        Ok(Plan { writes, subject: format!("chore(keyterms): {subject}") })
    }

    /// Writes a plan (refused when a file changed since it was read) and reads the lists again.
    /// Returns the files written, for the commit.
    pub fn save(&mut self, plan: &Plan, uses: &dyn Fn(&str) -> u64) -> Result<Vec<PathBuf>, Refusal> {
        for (p, _) in &plan.writes {
            let then = self.digests.iter().find(|(q, _)| q == p).map(|(_, d)| d.clone()).ok_or_else(|| Refusal::ReadOnly(format!("{} is not a file the panel edits", p.display())))?;
            if digest(p) != then {
                self.reload(uses);
                return Err(Refusal::Conflict(format!("{} changed since the panel read it: read again, redo the change", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())));
            }
        }
        let mut written = Vec::new();
        for (p, t) in &plan.writes {
            let tmp = p.with_extension("toml.panel-tmp");
            if let Err(e) = std::fs::write(&tmp, t).and_then(|_| std::fs::rename(&tmp, p)) {
                let _ = std::fs::remove_file(&tmp);
                self.reload(uses);
                return Err(Refusal::Invalid(vec![format!("{}: {e}", p.display())]));
            }
            written.push(p.clone());
        }
        self.reload(uses);
        Ok(written)
    }

    /// Plans and saves one edit.
    pub fn apply(&mut self, edit: &Edit, uses: &dyn Fn(&str) -> u64) -> Result<(Vec<PathBuf>, String), Refusal> {
        let plan = self.plan(edit)?;
        let files = self.save(&plan, uses)?;
        Ok((files, plan.subject))
    }

    /// The row index of a term (after a save, to keep it selected).
    pub fn find(&self, term: &str) -> Option<usize> {
        self.rows.iter().position(|r| keyterms::same_term(&r.term, term))
    }

    /// The new-term ideas when the list is full: editable rows, least used first.
    pub fn drop_candidates(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.order(SortBy::Uses, true).into_iter().filter(|i| self.rows[*i].editable() && self.rows[*i].kind != Kind::Email).collect();
        v.truncate(MAX_KEYTERMS);
        v
    }

    /// Short text for a commit body listing what changed (for logs).
    pub fn summary(added: &[String], removed: &[String]) -> String {
        [(!added.is_empty()).then(|| format!("add {}", short(added))), (!removed.is_empty()).then(|| format!("remove {}", short(removed)))].into_iter().flatten().collect::<Vec<_>>().join("; ")
    }
}

/// How a listed term matches what is typed in the add field (item 644), best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Match {
    /// The same term (folded): adding it would be refused as a duplicate.
    Same,
    /// The typed text starts it.
    Starts,
    /// The typed text is in its middle.
    Contains,
    /// It sounds like the typed text ([`keyterms::TWIN`] or more): adding both makes twins.
    SoundsLike,
}

/// The shortest typed text (folded characters) compared by sound: two letters sound like too much.
pub const SOUND_MIN_CHARS: usize = 3;

/// How `term` matches the typed text, folded once by the caller as `query` ([`keyterms::fold`]);
/// `raw` is the text as typed (an address is compared by sound half by half). None: no match, or
/// nothing typed that folds to a letter or digit.
pub fn match_of(raw: &str, query: &str, term: &str, like: &mut keyterms::Likeness) -> Option<Match> {
    if query.is_empty() {
        return None;
    }
    let t = keyterms::fold(term);
    if t == query {
        Some(Match::Same)
    } else if t.starts_with(query) {
        Some(Match::Starts)
    } else if t.contains(query) {
        Some(Match::Contains)
    } else if query.chars().count() >= SOUND_MIN_CHARS && like.score(raw, term) >= keyterms::TWIN {
        Some(Match::SoundsLike)
    } else {
        None
    }
}

/// What the panel window shows and does, the same on every system: the [`Panel`], the sort, the rows
/// in view order, a pending add waiting for a term to drop, and the status line. Each shell maps its
/// table's row `v` (view order) through this, so no shell sorts, plans or words a refusal itself.
pub struct Session {
    pub panel: Panel,
    pub sort: SortBy,
    pub ascending: bool,
    /// Indexes into `panel.rows`, in view order.
    pub order: Vec<usize>,
    /// A term the person added while the list was full: waiting for the one to drop.
    pub pending: Option<(String, Option<Kind>)>,
    /// The status line and whether it is a problem.
    pub status: (String, bool),
    /// The add field's text as typed (item 644): the rows shown are the terms it matches.
    pub query: String,
    /// The add row's kind choice: the next term's kind, and the only kind shown (None: Auto, all).
    pub kind: Option<Kind>,
    /// Each row's match (indexes into `panel.rows`), while something is typed.
    matches: Vec<Option<Match>>,
    like: keyterms::Likeness,
    uses: Box<dyn Fn(&str) -> u64>,
}

/// A save the shell commits (on a thread of its own: git may push).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub files: Vec<PathBuf>,
    pub subject: String,
}

/// The table's columns, in order: their keys (also the sort keys) and titles.
pub const COLUMNS: [(&str, &str); 4] = [("term", "Key term"), ("kind", "Kind"), ("source", "List"), ("uses", "Uses")];
/// The kind choices a kind cell offers, in order.
pub const KINDS: [Kind; 3] = [Kind::Name, Kind::Term, Kind::Email];
/// The add row's kind choices: Auto (guessed), then [`KINDS`].
pub const ADD_KINDS: [&str; 4] = ["Auto", "Name", "Term", "Email"];

/// The kind the add row's choice `i` ([`ADD_KINDS`]) means: None for Auto (guessed, and no filter).
pub fn add_kind(i: usize) -> Option<Kind> {
    i.checked_sub(1).and_then(|k| KINDS.get(k).copied())
}

/// A kind's plural, for the status line.
fn kind_plural(k: Kind) -> &'static str {
    match k {
        Kind::Name => "names",
        Kind::Term => "terms",
        Kind::Email => "email addresses",
    }
}

impl Session {
    pub fn new(r: Resolved, uses: Box<dyn Fn(&str) -> u64>) -> Session {
        let panel = Panel::load(r, &*uses);
        let mut s = Session { panel, sort: SortBy::Term, ascending: true, order: Vec::new(), pending: None, status: (String::new(), false), query: String::new(), kind: None, matches: Vec::new(), like: keyterms::Likeness::default(), uses };
        s.resort();
        s.status = match s.panel.problems.first() {
            Some(p) => (format!("The lists do not load: {p}"), true),
            None => (String::new(), false),
        };
        s
    }

    /// The rows in view: every row in the chosen sort, narrowed to the chosen kind and to the matches
    /// while something is typed (neither while a full list waits for the term to drop: every term is a
    /// choice then).
    fn resort(&mut self) {
        let folded = keyterms::fold(&self.query);
        let like = &mut self.like;
        self.matches = if folded.is_empty() { Vec::new() } else { self.panel.rows.iter().map(|r| match_of(&self.query, &folded, &r.term, like)).collect() };
        let mut order = self.panel.order(self.sort, self.ascending);
        if self.pending.is_none() {
            let rows = &self.panel.rows;
            order.retain(|i| self.kind.is_none_or(|k| rows[*i].kind == k) && (self.matches.is_empty() || self.matches[*i].is_some()));
        }
        self.order = order;
    }

    /// The add row's kind menu changed: the next term's kind, and the table shows only that
    /// kind (Auto: all). `i` indexes [`ADD_KINDS`].
    pub fn set_add_kind(&mut self, i: usize) {
        let kind = add_kind(i);
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.resort();
        if self.pending.is_none() {
            self.status = self.match_line();
        }
    }

    /// The add field's text changed (every keystroke, a paste): the table narrows to the matching terms
    /// and the status line names a duplicate or a sound-alike (item 644).
    pub fn set_query(&mut self, text: &str) {
        if self.query == text {
            return;
        }
        self.query = text.to_string();
        self.resort();
        if self.pending.is_some() {
            return;
        }
        self.status = self.match_line();
    }

    /// A row's match to the typed text (view order); None when nothing is typed or it does not match.
    pub fn match_at(&self, v: usize) -> Option<Match> {
        self.order.get(v).and_then(|i| self.matches.get(*i).copied().flatten())
    }

    /// The status line for what is typed and the kind shown: the duplicate, the sound-alikes (of any
    /// kind: one the kind menu hides is named with its kind), or how many terms are shown.
    fn match_line(&self) -> (String, bool) {
        let q = self.query.split_whitespace().collect::<Vec<_>>().join(" ");
        if self.matches.is_empty() {
            return match self.kind {
                None => (String::new(), false),
                Some(k) => (format!("{} of {} shown: {}", self.order.len(), self.panel.rows.len(), kind_plural(k)), false),
            };
        }
        // Every listed term in view order, the ones of another kind too: adding a duplicate is refused
        // whatever the menu shows.
        let all = self.panel.order(self.sort, self.ascending);
        let with = |m: Match| -> Vec<&Row> { all.iter().filter(|i| self.matches[**i] == Some(m)).map(|i| &self.panel.rows[*i]).collect() };
        let hidden = |r: &Row| self.kind.is_some_and(|k| r.kind != k);
        let name = |r: &Row| if hidden(r) { format!("\u{201C}{}\u{201D} (a {})", r.term, kind_label(r.kind)) } else { format!("\u{201C}{}\u{201D}", r.term) };
        let quoted = |rows: &[&Row]| rows.iter().take(3).map(|r| name(r)).collect::<Vec<_>>().join(", ") + if rows.len() > 3 { ", …" } else { "" };
        if let Some(r) = with(Match::Same).first() {
            let kind = if hidden(r) { format!(", a {}", kind_label(r.kind)) } else { String::new() };
            return (format!("Already listed: \u{201C}{}\u{201D} ({}{kind})", r.term, r.source.label()), true);
        }
        let alike = with(Match::SoundsLike);
        if !alike.is_empty() {
            return (format!("\u{201C}{q}\u{201D} sounds like {}: adding it makes a twin", quoted(&alike)), true);
        }
        if let Some(k) = self.kind {
            return (format!("{} of {} shown: {} matching \u{201C}{q}\u{201D}", self.order.len(), self.panel.rows.len(), kind_plural(k)), false);
        }
        match self.order.len() {
            0 => (format!("No listed term matches \u{201C}{q}\u{201D}"), false),
            1 => (format!("1 listed term matches \u{201C}{q}\u{201D}"), false),
            n => (format!("{n} listed terms match \u{201C}{q}\u{201D}"), false),
        }
    }

    pub fn set_sort(&mut self, by: SortBy, ascending: bool) {
        self.sort = by;
        self.ascending = ascending;
        self.resort();
    }

    /// The header line (the count against the cap).
    pub fn header(&self) -> String {
        self.panel.count_line()
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn row(&self, v: usize) -> Option<&Row> {
        self.order.get(v).and_then(|i| self.panel.rows.get(*i))
    }

    /// A cell's text (`kind` gives the kind's label; a shell with a pop-up uses [`Session::kind_index`]).
    pub fn cell(&self, v: usize, column: &str) -> String {
        let Some(r) = self.row(v) else { return String::new() };
        match column {
            "term" => r.term.clone(),
            "kind" => kind_label(r.kind).into(),
            "source" => r.source.label().into(),
            "uses" => r.uses.to_string(),
            _ => String::new(),
        }
    }

    /// The row's kind as an index into [`KINDS`].
    pub fn kind_index(&self, v: usize) -> usize {
        self.row(v).and_then(|r| KINDS.iter().position(|k| *k == r.kind)).unwrap_or(0)
    }

    /// Whether a cell can be edited in place (term and kind of a row in an editable file).
    pub fn editable(&self, v: usize, column: &str) -> bool {
        self.pending.is_none() && matches!(column, "term" | "kind") && self.row(v).is_some_and(Row::editable)
    }

    /// The view row of a term (to keep it selected after a save).
    pub fn view_row(&self, term: &str) -> Option<usize> {
        let i = self.panel.find(term)?;
        self.order.iter().position(|x| *x == i)
    }

    fn done(&mut self, r: Result<(Vec<PathBuf>, String), Refusal>) -> Option<Saved> {
        self.resort();
        match r {
            Ok((files, subject)) => {
                self.status = (format!("Saved: {}", subject.trim_start_matches("chore(keyterms): ")), false);
                Some(Saved { files, subject })
            }
            Err(e) => {
                self.status = (e.message(), !matches!(e, Refusal::Nothing));
                None
            }
        }
    }

    /// Adds a term; when the list is full, starts asking which term to drop (sorted least used first).
    pub fn add(&mut self, term: &str, kind: Option<Kind>) -> Option<Saved> {
        let edit = Edit::Add { term: term.to_string(), kind };
        match self.panel.plan(&edit) {
            Err(Refusal::Full { count, cap, email }) => {
                self.pending = Some((term.split_whitespace().collect::<Vec<_>>().join(" "), kind));
                self.set_sort(SortBy::Uses, true);
                let what = if email { "email addresses" } else { "names and terms" };
                self.status = (format!("{count} of {cap} {what}: pick one to drop for \u{201C}{}\u{201D}, then Drop and add (Esc cancels)", self.pending.as_ref().map(|p| p.0.as_str()).unwrap_or_default()), true);
                None
            }
            Err(e) => self.done(Err(e)),
            Ok(plan) => {
                let r = self.panel.save(&plan, &*self.uses).map(|f| (f, plan.subject.clone()));
                if r.is_ok() {
                    // The shell clears its field: the whole list shows again, the new term in it.
                    self.query.clear();
                }
                self.done(r)
            }
        }
    }

    /// The pending add, with view row `v` dropped.
    pub fn drop_and_add(&mut self, v: usize) -> Option<Saved> {
        let (term, kind) = self.pending.clone()?;
        let drop = self.order.get(v).copied()?;
        let r = self.panel.apply(&Edit::Replace { drop, term, kind }, &*self.uses);
        if r.is_ok() || matches!(r, Err(Refusal::Conflict(_))) {
            self.pending = None;
        }
        if r.is_ok() {
            self.query.clear();
        }
        self.done(r)
    }

    pub fn cancel_drop(&mut self) {
        if self.pending.take().is_some() {
            self.resort();
            self.status = ("Not added".into(), false);
        }
    }

    pub fn change_term(&mut self, v: usize, term: &str) -> Option<Saved> {
        let (i, kind) = self.order.get(v).and_then(|i| self.panel.rows.get(*i).map(|r| (*i, r.kind)))?;
        let r = self.panel.apply(&Edit::Change { row: i, term: term.to_string(), kind }, &*self.uses);
        self.done(r)
    }

    pub fn change_kind(&mut self, v: usize, kind: Kind) -> Option<Saved> {
        let (i, term) = self.order.get(v).and_then(|i| self.panel.rows.get(*i).map(|r| (*i, r.term.clone())))?;
        let r = self.panel.apply(&Edit::Change { row: i, term, kind }, &*self.uses);
        self.done(r)
    }

    pub fn remove(&mut self, v: usize) -> Option<Saved> {
        let i = self.order.get(v).copied()?;
        let r = self.panel.apply(&Edit::Remove { row: i }, &*self.uses);
        self.done(r)
    }

    /// Reads the files again (the panel came back to the front, or a conflict).
    pub fn reload(&mut self) {
        self.panel.reload(&*self.uses);
        self.resort();
    }

    /// A change saved earlier (this panel's, `dictation add`'s) whose commit could not be made then: the shell
    /// commits it when the panel opens, as it commits a save.
    pub fn owed(&self) -> Option<Saved> {
        let files: Vec<PathBuf> = std::iter::once(self.panel.r.own_file.clone()).chain(common_file(&self.panel.r)).collect();
        crate::add::owes_commit(&files).then(|| Saved { files, subject: String::new() })
    }

    /// The commit's outcome, for the status line.
    pub fn committed(&mut self, results: &[crate::add::GitResult]) {
        let mut parts = Vec::new();
        for g in results {
            parts.push(match (&g.commit, g.pushed, &g.reason) {
                (Some(c), true, _) => format!("committed {c} and pushed"),
                (Some(c), false, Some(r)) if r.starts_with("no upstream") => format!("committed {c}"),
                (Some(c), false, r) => format!("committed {c}, not pushed yet ({})", r.clone().unwrap_or_default()),
                (None, _, Some(r)) => format!("not committed: {r}"),
                (None, _, None) => "not committed".into(),
            });
        }
        if !parts.is_empty() {
            let bad = results.iter().any(|g| g.commit.is_none() && g.reason.as_deref() != Some("no change against HEAD"));
            let (parts, before) = (parts.join("; "), &self.status.0);
            // Two edits in one commit: said once.
            if !before.ends_with(&parts) {
                self.status = (if before.is_empty() { parts } else { format!("{before} · {parts}") }, bad || self.status.1);
            }
        }
    }
}

/// [`read_doc`] on text not yet written.
fn read_doc_text(p: &Path, text: &str) -> Result<(), String> {
    let mut table: toml::Table = toml::from_str(text).map_err(|e| format!("{}: {}", p.display(), e.message()))?;
    table.remove("remove");
    keyterms::parse(&toml::to_string(&table).unwrap_or_default()).map(|_| ()).map_err(|e| format!("{}: {}", p.display(), e.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{resolve, FolderConfig, Kind as LKind};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kt-panel-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entries(terms: &[(&str, &str)]) -> String {
        let mut s = String::from("schema = 1\n");
        for (t, k) in terms {
            s.push_str(&format!("[[keyterm]]\nterm = {t:?}\nkind = {k:?}\n"));
        }
        s
    }

    fn panel(d: &Path) -> Panel {
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(LKind::Keyterms, false);
        let r = resolve(LKind::Keyterms, d, d, &cfg, &|_| None);
        Panel::load(r, &|f| if f == "clickhouse" { 7 } else { 0 })
    }

    fn setup(tag: &str) -> PathBuf {
        let d = scratch(tag);
        std::fs::write(d.join("keyterms-common.toml"), entries(&[("Inkwire", "term"), ("ClickHouse", "term")])).unwrap();
        std::fs::write(d.join("keyterms.toml"), format!("# mine, synthetic\n{}", entries(&[("Tailscale", "term"), ("Restate", "term")]))).unwrap();
        std::fs::write(d.join("keyterms-contacts.toml"), entries(&[("Odalys Fairweather", "name"), ("o.fairweather@example.com", "email")])).unwrap();
        d
    }

    #[test]
    fn lists_every_layer_with_its_source_and_counts() {
        let d = setup("list");
        let p = panel(&d);
        assert!(p.problems.is_empty(), "{:?}", p.problems);
        let got: Vec<(&str, Source, bool)> = p.rows.iter().map(|r| (r.term.as_str(), r.source, r.editable())).collect();
        assert_eq!(got, vec![("Inkwire", Source::Common, true), ("ClickHouse", Source::Common, true), ("Tailscale", Source::Own, true), ("Restate", Source::Own, true), ("Odalys Fairweather", Source::Contacts, false), ("o.fairweather@example.com", Source::Contacts, false)]);
        assert_eq!((p.names_terms(), p.emails()), (5, 1));
        assert_eq!(p.count_line(), format!("5 of {MAX_KEYTERMS} names and terms · 1 email address"));
        assert_eq!(p.rows[1].uses, 7);
    }

    #[test]
    fn sorts_by_each_column_both_ways() {
        let d = setup("sort");
        let p = panel(&d);
        let terms = |o: Vec<usize>| o.into_iter().map(|i| p.rows[i].term.clone()).collect::<Vec<_>>();
        assert_eq!(terms(p.order(SortBy::Term, true))[..3], ["ClickHouse", "Inkwire", "Odalys Fairweather"]);
        assert_eq!(terms(p.order(SortBy::Term, false))[0], "Tailscale");
        assert_eq!(terms(p.order(SortBy::Uses, false))[0], "ClickHouse");
        assert_eq!(terms(p.order(SortBy::Kind, true))[0], "o.fairweather@example.com");
        assert_eq!(terms(p.order(SortBy::Source, false))[..2], ["o.fairweather@example.com", "Odalys Fairweather"]);
    }

    #[test]
    fn add_change_remove_write_the_right_file_and_keep_its_header() {
        let d = setup("edit");
        let mut p = panel(&d);
        let (files, subject) = p.apply(&Edit::Add { term: "  Siobhan   Nguyen ".into(), kind: None }, &|_| 0).unwrap();
        assert_eq!((files, subject.as_str()), (vec![d.join("keyterms.toml")], "chore(keyterms): add Siobhan Nguyen"));
        let own = std::fs::read_to_string(d.join("keyterms.toml")).unwrap();
        assert!(own.starts_with("# mine, synthetic\nschema = 1\n") && own.contains("term = \"Siobhan Nguyen\"\nkind = \"name\""), "{own}");
        let i = p.find("ClickHouse").unwrap();
        let (files, subject) = p.apply(&Edit::Change { row: i, term: "Click House DB".into(), kind: Kind::Term }, &|_| 0).unwrap();
        assert_eq!((files, subject.as_str()), (vec![d.join("keyterms-common.toml")], "chore(keyterms): change ClickHouse to Click House DB"));
        assert!(std::fs::read_to_string(d.join("keyterms-common.toml")).unwrap().contains("Click House DB"));
        let i = p.find("Restate").unwrap();
        assert_eq!(p.apply(&Edit::Remove { row: i }, &|_| 0).unwrap().1, "chore(keyterms): remove Restate");
        assert!(p.find("Restate").is_none());
        // Read-only rows, duplicates, an empty term and a no-op are refused, and nothing is written.
        let before = std::fs::read_to_string(d.join("keyterms.toml")).unwrap();
        let c = p.find("Odalys Fairweather").unwrap();
        assert!(matches!(p.plan(&Edit::Remove { row: c }), Err(Refusal::ReadOnly(_))));
        assert!(matches!(p.plan(&Edit::Add { term: "inkwire".into(), kind: None }), Err(Refusal::Duplicate(_))));
        assert!(matches!(p.plan(&Edit::Add { term: "  ".into(), kind: None }), Err(Refusal::Nothing)));
        let t = p.find("Tailscale").unwrap();
        assert_eq!(p.plan(&Edit::Change { row: t, term: "Tailscale".into(), kind: Kind::Term }), Err(Refusal::Nothing));
        assert!(matches!(p.plan(&Edit::Change { row: t, term: "Inkwire".into(), kind: Kind::Term }), Err(Refusal::Duplicate(_))));
        assert!(matches!(p.plan(&Edit::Add { term: "a@b".into(), kind: Some(Kind::Email) }), Err(Refusal::Invalid(_))));
        assert_eq!(std::fs::read_to_string(d.join("keyterms.toml")).unwrap(), before);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_full_list_asks_which_to_drop_and_replace_does_both_in_one_save() {
        let d = setup("full");
        let mine: Vec<(String, &str)> = (0..MAX_KEYTERMS - 3).map(|i| (format!("Term{i}"), "term")).collect();
        let refs: Vec<(&str, &str)> = mine.iter().map(|(t, k)| (t.as_str(), *k)).collect();
        std::fs::write(d.join("keyterms.toml"), entries(&refs)).unwrap();
        let mut p = panel(&d);
        assert_eq!(p.names_terms(), MAX_KEYTERMS);
        assert!(p.full());
        assert_eq!(p.plan(&Edit::Add { term: "Brotli".into(), kind: None }), Err(Refusal::Full { count: MAX_KEYTERMS, cap: MAX_KEYTERMS, email: false }));
        assert!(Refusal::Full { count: MAX_KEYTERMS, cap: MAX_KEYTERMS, email: false }.message().ends_with("choose one to drop"));
        // An address has its own cap: still added.
        assert!(p.plan(&Edit::Add { term: "new@example.com".into(), kind: None }).is_ok());
        // The least-used editable names and terms are offered first; contacts never.
        let offered = p.drop_candidates();
        assert!(offered.iter().all(|i| p.rows[*i].editable()));
        assert_eq!(p.rows[*offered.last().unwrap()].term, "ClickHouse");
        let drop = p.find("Inkwire").unwrap();
        let (files, subject) = p.apply(&Edit::Replace { drop, term: "Brotli".into(), kind: None }, &|_| 0).unwrap();
        assert_eq!(subject, "chore(keyterms): add Brotli; remove Inkwire");
        assert_eq!(files.len(), 2, "common lost one, own gained one: {files:?}");
        assert_eq!(p.names_terms(), MAX_KEYTERMS);
        assert!(p.find("Brotli").is_some() && p.find("Inkwire").is_none());
        // Dropping a contact is refused (read-only).
        let c = p.find("Odalys Fairweather").unwrap();
        assert!(matches!(p.plan(&Edit::Replace { drop: c, term: "Zstd".into(), kind: None }), Err(Refusal::ReadOnly(_))));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_file_changed_on_disk_is_a_conflict_and_the_panel_reads_again() {
        let d = setup("conflict");
        let mut p = panel(&d);
        let plan = p.plan(&Edit::Add { term: "Karabiner".into(), kind: None }).unwrap();
        std::fs::write(d.join("keyterms.toml"), entries(&[("Tailscale", "term"), ("Brotli", "term")])).unwrap();
        assert!(matches!(p.save(&plan, &|_| 0), Err(Refusal::Conflict(_))));
        assert!(p.find("Brotli").is_some(), "read again after the conflict");
        assert!(p.find("Karabiner").is_none());
        assert!(p.apply(&Edit::Add { term: "Karabiner".into(), kind: None }, &|_| 0).is_ok());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_remove_list_and_a_missing_own_file_are_handled() {
        let d = setup("remove");
        std::fs::write(d.join("keyterms.toml"), "# mine\nschema = 1\nremove = [\"Example Term\"]\n").unwrap();
        let mut p = panel(&d);
        p.apply(&Edit::Add { term: "Brotli".into(), kind: None }, &|_| 0).unwrap();
        let own = std::fs::read_to_string(d.join("keyterms.toml")).unwrap();
        assert!(own.starts_with("# mine\nschema = 1\nremove = [\"Example Term\"]\n"), "{own}");
        std::fs::remove_file(d.join("keyterms.toml")).unwrap();
        p.reload(&|_| 0);
        p.apply(&Edit::Add { term: "Zstd".into(), kind: None }, &|_| 0).unwrap();
        assert!(std::fs::read_to_string(d.join("keyterms.toml")).unwrap().starts_with(NEW_HEADER));
        // A file with keys the panel does not keep is not rewritten.
        std::fs::write(d.join("keyterms.toml"), "schema = 1\nnote = \"x\"\n").unwrap();
        p.reload(&|_| 0);
        if p.problems.is_empty() {
            assert!(matches!(p.plan(&Edit::Add { term: "Mold".into(), kind: None }), Err(Refusal::Invalid(_))));
        }
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_session_maps_view_rows_sorts_and_asks_for_a_drop_when_full() {
        let d = setup("session");
        let mine: Vec<(String, &str)> = (0..MAX_KEYTERMS - 3).map(|i| (format!("Term{i:03}"), "term")).collect();
        let refs: Vec<(&str, &str)> = mine.iter().map(|(t, k)| (t.as_str(), *k)).collect();
        std::fs::write(d.join("keyterms.toml"), entries(&refs)).unwrap();
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(LKind::Keyterms, false);
        let mut s = Session::new(resolve(LKind::Keyterms, &d, &d, &cfg, &|_| None), Box::new(|f| if f == "term000" { 9 } else { 0 }));
        assert_eq!(s.header(), format!("{MAX_KEYTERMS} of {MAX_KEYTERMS} names and terms · 1 email address"));
        assert_eq!(s.cell(0, "term"), "ClickHouse");
        let contact = s.view_row("Odalys Fairweather").unwrap();
        assert!(!s.editable(contact, "term") && s.editable(0, "term") && !s.editable(0, "uses"));
        assert_eq!((s.cell(contact, "source"), s.cell(contact, "kind")), ("contacts".to_string(), "name".to_string()));
        // Full: the add waits for a drop; the view is least used first; editing is off meanwhile.
        assert!(s.add("Brotli", None).is_none());
        assert!(s.pending.is_some() && s.status.1 && s.status.0.contains("pick one to drop"), "{:?}", s.status);
        assert_eq!((s.sort, s.ascending), (SortBy::Uses, true));
        assert!(!s.editable(0, "term"));
        let drop = s.view_row("Term001").unwrap();
        let saved = s.drop_and_add(drop).unwrap();
        assert_eq!(saved.subject, "chore(keyterms): add Brotli; remove Term001");
        assert!(s.pending.is_none() && !s.status.1, "{:?}", s.status);
        assert!(s.view_row("Brotli").is_some() && s.view_row("Term001").is_none());
        // Cancel a pending add; change and remove through view rows.
        assert!(s.add("Zstd", None).is_none());
        s.cancel_drop();
        assert!(s.pending.is_none() && s.view_row("Zstd").is_none());
        s.set_sort(SortBy::Term, false);
        let v = s.view_row("Term002").unwrap();
        assert_eq!(s.change_term(v, "Term two").unwrap().subject, "chore(keyterms): change Term002 to Term two");
        let v = s.view_row("Term two").unwrap();
        assert_eq!(s.change_kind(v, Kind::Name).unwrap().subject, "chore(keyterms): Term two is a name");
        assert_eq!(s.kind_index(s.view_row("Term two").unwrap()), 0);
        let v = s.view_row("Term two").unwrap();
        assert!(s.remove(v).is_some());
        let contact = s.view_row("Odalys Fairweather").unwrap();
        assert!(s.remove(contact).is_none() && s.status.1, "{:?}", s.status);
        s.committed(&[crate::add::GitResult { repo: true, committed: true, commit: Some("abc1234".into()), reason: Some("no upstream branch: committed only".into()), ..Default::default() }]);
        assert!(s.status.0.ends_with("committed abc1234"), "{:?}", s.status);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_save_commits_with_the_edited_by_trailer() {
        let d = setup("git");
        let git = |a: &[&str]| std::process::Command::new("git").arg("-C").arg(&d).args(a).output().unwrap();
        git(&["init", "-q"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "add", "-A"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "init"]);
        let mut p = panel(&d);
        let (files, subject) = p.apply(&Edit::Add { term: "Brotli".into(), kind: None }, &|_| 0).unwrap();
        let r = crate::add::commit_edited_files(&files, &subject, "keyterm panel", 1, &|_| {});
        assert_eq!(r.len(), 1);
        assert!(r[0].committed, "{r:?}");
        assert_eq!(r[0].reason.as_deref(), Some("no upstream branch: committed only"));
        let log = String::from_utf8_lossy(&git(&["log", "-1", "--format=%B"]).stdout).into_owned();
        assert!(log.starts_with("chore(keyterms): add Brotli") && log.contains("Edited-By: keyterm-panel"), "{log}");
        let names = String::from_utf8_lossy(&git(&["show", "--name-only", "--format=", "HEAD"]).stdout).trim().to_string();
        assert_eq!(names, "keyterms.toml");
        // Nothing changed against HEAD: no commit.
        assert!(!crate::add::commit_edited_files(&files, &subject, "keyterm panel", 1, &|_| {})[0].committed);
        std::fs::remove_dir_all(&d).ok();
    }
    /// Two edits close together meet in git every time here: a hook keeps the first commit inside git (holding
    /// `index.lock`) until the second edit is saved and its commit has started.
    #[test]
    fn an_edit_saved_while_the_edit_before_it_is_in_git_is_committed_too() {
        let d = setup("meet");
        let git = |a: &[&str]| String::from_utf8_lossy(&std::process::Command::new("git").arg("-C").arg(&d).args(a).output().unwrap().stdout).trim().to_string();
        git(&["init", "-q"]);
        for (k, v) in [("user.name", "t"), ("user.email", "t@example.com"), ("core.hooksPath", ".git/hooks"), ("commit.gpgsign", "false")] {
            git(&["config", k, v]);
        }
        git(&["add", "-A"]);
        git(&["commit", "-qnm", "init"]);
        std::fs::create_dir_all(d.join(".git/hooks")).unwrap();
        let hook = d.join(".git/hooks/prepare-commit-msg");
        std::fs::write(&hook, "#!/bin/sh\ntouch .git/in-hook\nsleep 1\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut p = panel(&d);
        let start = |(files, subject): (Vec<PathBuf>, String)| std::thread::spawn(move || crate::add::commit_edited_files(&files, &subject, "keyterm panel", 1, &|_| {}));
        let first = start(p.apply(&Edit::Add { term: "Brotli".into(), kind: None }, &|_| 0).unwrap());
        while !d.join(".git/in-hook").exists() {
            assert!(!first.is_finished(), "the first commit never held the index");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let second = start(p.apply(&Edit::Add { term: "Zstd".into(), kind: None }, &|_| 0).unwrap());
        let (a, b) = (first.join().unwrap(), second.join().unwrap());
        assert!(a[0].committed && b[0].committed, "{a:?} {b:?}");
        assert_eq!(git(&["status", "--porcelain"]), "", "nothing left uncommitted");
        let log = git(&["log", "--format=%B"]);
        assert!(log.contains("chore(keyterms): add Brotli") && log.contains("chore(keyterms): add Zstd"), "{log}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn live_search_matches_start_middle_case_chinese_and_sound_on_every_keystroke() {
        let d = scratch("search");
        std::fs::write(d.join("keyterms.toml"), entries(&[("Siobhan Nguyen", "name"), ("ClickHouse", "term"), ("深圳市", "term"), ("Tailscale", "term"), ("rowan@example.org", "email")])).unwrap();
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(LKind::Keyterms, false);
        let mut s = Session::new(resolve(LKind::Keyterms, &d, &d, &cfg, &|_| None), Box::new(|_| 0));
        let shown = |s: &Session| (0..s.len()).map(|v| s.cell(v, "term")).collect::<Vec<_>>();
        assert_eq!(s.len(), 5);
        // Every keystroke narrows: the start, then the middle, any case.
        s.set_query("c");
        assert_eq!(shown(&s), vec!["ClickHouse", "Tailscale"], "start (ClickHouse) and middle (Tailscale)");
        assert_eq!((s.match_at(0), s.match_at(1)), (Some(Match::Starts), Some(Match::Contains)));
        s.set_query("CLICKH");
        assert_eq!(shown(&s), vec!["ClickHouse"]);
        assert_eq!(s.status, ("1 listed term matches \u{201C}CLICKH\u{201D}".to_string(), false));
        s.set_query("click house");
        assert_eq!(s.match_at(0), Some(Match::Same));
        assert_eq!(s.status, ("Already listed: \u{201C}ClickHouse\u{201D} (mine)".to_string(), true));
        // Chinese: the middle of a term, as written.
        s.set_query("圳");
        assert_eq!(shown(&s), vec!["深圳市"]);
        assert_eq!(s.match_at(0), Some(Match::Contains));
        // A sound-alike twin is named before it is added.
        s.set_query("Siobhan Nguen");
        assert_eq!(shown(&s), vec!["Siobhan Nguyen"]);
        assert_eq!(s.match_at(0), Some(Match::SoundsLike));
        assert!(s.status.0.contains("sounds like \u{201C}Siobhan Nguyen\u{201D}") && s.status.1, "{:?}", s.status);
        s.set_query("rowen@example.org");
        assert_eq!(shown(&s), vec!["rowan@example.org"], "an address by its two halves");
        s.set_query("zzz");
        assert!(s.is_empty());
        assert_eq!(s.status.0, "No listed term matches \u{201C}zzz\u{201D}");
        // Two letters are not compared by sound; punctuation alone is no search.
        s.set_query("xq");
        assert!(s.is_empty());
        s.set_query("  ·");
        assert_eq!(s.len(), 5);
        // An add through a filter saves, clears the query and shows the whole list with the new term.
        s.set_query("Restate");
        assert!(s.is_empty());
        assert!(s.add("Restate", None).is_some());
        assert_eq!(s.query, "");
        assert_eq!(s.len(), 6);
        assert!(s.view_row("Restate").is_some());
        // A duplicate typed in full is refused and stays shown.
        s.set_query("tailscale");
        assert!(s.add("tailscale", None).is_none());
        assert_eq!(shown(&s), vec!["Tailscale"]);
    }

    #[test]
    fn the_kind_menu_filters_the_list_and_combines_with_the_search() {
        let d = scratch("kindfilter");
        std::fs::write(d.join("keyterms.toml"), entries(&[("Siobhan Nguyen", "name"), ("ClickHouse", "term"), ("Clazmor Quell", "name"), ("Tailscale", "term"), ("rowan@example.org", "email")])).unwrap();
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(LKind::Keyterms, false);
        let mut s = Session::new(resolve(LKind::Keyterms, &d, &d, &cfg, &|_| None), Box::new(|_| 0));
        let shown = |s: &Session| (0..s.len()).map(|v| s.cell(v, "term")).collect::<Vec<_>>();
        let header = s.header();
        assert_eq!((add_kind(0), add_kind(1), add_kind(2), add_kind(3), add_kind(4)), (None, Some(Kind::Name), Some(Kind::Term), Some(Kind::Email), None));
        // Name, Term, Email: only that kind; the header keeps the totals, the status says how many.
        s.set_add_kind(1);
        assert_eq!(shown(&s), vec!["Clazmor Quell", "Siobhan Nguyen"]);
        assert_eq!(s.status, ("2 of 5 shown: names".to_string(), false));
        assert_eq!(s.header(), header);
        s.set_add_kind(3);
        assert_eq!(shown(&s), vec!["rowan@example.org"]);
        assert_eq!(s.status.0, "1 of 5 shown: email addresses");
        // Both apply: the kind and the typed text.
        s.set_add_kind(2);
        s.set_query("cl");
        assert_eq!(shown(&s), vec!["ClickHouse"], "Clazmor Quell matches but is a name");
        assert_eq!(s.status, ("1 of 5 shown: terms matching \u{201C}cl\u{201D}".to_string(), false));
        // A duplicate the menu hides is still named, with its kind.
        s.set_query("clazmor quell");
        assert!(s.is_empty());
        assert_eq!(s.status, ("Already listed: \u{201C}Clazmor Quell\u{201D} (mine, a name)".to_string(), true));
        s.set_query("Siobhan Nguen");
        assert!(s.status.0.contains("sounds like \u{201C}Siobhan Nguyen\u{201D} (a name)") && s.status.1, "{:?}", s.status);
        // Auto shows all again, and the search alone.
        s.set_add_kind(0);
        s.set_query("cl");
        assert_eq!(shown(&s), vec!["Clazmor Quell", "ClickHouse"]);
        assert_eq!(s.status.0, "2 listed terms match \u{201C}cl\u{201D}");
        s.set_query("");
        assert_eq!((s.len(), s.status.0.as_str()), (5, ""));
        // An add with Name chosen is a name, shown under the filter that stays on.
        s.set_add_kind(1);
        assert!(s.add("Quinn Abara", s.kind).is_some());
        assert_eq!(s.panel.rows[s.panel.find("Quinn Abara").unwrap()].kind, Kind::Name);
        assert_eq!(s.kind, Some(Kind::Name));
        assert_eq!(shown(&s), vec!["Clazmor Quell", "Quinn Abara", "Siobhan Nguyen"]);
    }

    #[test]
    fn a_term_saved_mid_dictation_is_in_the_list_the_request_reads() {
        // Item 644: every shell reads the list through layers::kept_load when the speech is finished and
        // the polish request (or the raw path's correction) is built, so a term the panel saves while
        // the person is still speaking is in that dictation's request.
        static KEPT: std::sync::Mutex<crate::kept::Kept<Vec<Keyterm>>> = std::sync::Mutex::new(crate::kept::Kept::new());
        let d = setup("midrecording");
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(LKind::Keyterms, false);
        let r = resolve(LKind::Keyterms, &d, &d, &cfg, &|_| None);
        let read = || layers::kept_load(&KEPT, &r, &d, &|_| {}, || layers::keyterms(&r).map(|(l, _)| l)).0.unwrap();
        let at_start = read();
        assert!(!at_start.iter().any(|k| k.term == "Quokka Labs"));
        let mut s = Session::new(r.clone(), Box::new(|_| 0));
        assert!(s.add("Quokka Labs", None).is_some());
        let at_request = read();
        assert!(at_request.iter().any(|k| k.term == "Quokka Labs"), "the request reads the list as it is when it is built");
    }

}
