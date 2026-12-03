//! Server-side support for the `compare` husky.
//!
//! A compare node is an ordinary task whose `view` is `compare`. Its prompt
//! already contains every wired dependency as a `# <id>` section; the agent's
//! reply carries one fenced `zori-compare` JSON block. This module owns the
//! pure half of that protocol: extracting and validating the block, anchoring
//! every verbatim quote back into its source output, building the resolved
//! report served to the console, and rendering the bounded same-session fix
//! request when a quote cannot be found.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::config::Task;
use crate::state::{Role, RunState, TaskNode, TaskStatus};

/// The fence language tag carrying the machine-readable comparison.
pub const FENCE_TAG: &str = "zori-compare";

/// How many same-session repair turns zori spends on an invalid block or on
/// quotes it cannot anchor. A compare node still settles Done when the budget
/// is exhausted; the report honestly remains partial or invalid.
pub const MAX_COMPARE_FIXES: u32 = 2;

/// A tagged block and the reply text outside it. The analysis is the prose the
/// console renders; offsets in the block always refer to source outputs, never
/// to this text.
#[derive(Debug)]
pub struct Extracted<'a> {
    pub block: &'a str,
    pub analysis: String,
}

/// Extract the body of the last fenced `zori-compare` block, using the same
/// line/fence rules as the flow-proposal scanner: backticks or tildes, three
/// or more opening markers, and a closing run at least as long as the opening
/// one. An unterminated fence is incomplete model output, not a block.
pub fn extract(reply: &str) -> Option<Extracted<'_>> {
    struct Open {
        marker: char,
        run: usize,
        lang: String,
        open_start: usize,
        body_start: usize,
    }

    fn fence_open(t: &str) -> Option<(char, usize, String)> {
        let marker = t.chars().next()?;
        if marker != '`' && marker != '~' {
            return None;
        }
        let run = t.chars().take_while(|&c| c == marker).count();
        if run < 3 {
            return None;
        }
        let lang = t[run..].trim();
        if lang.chars().all(|c| c == marker) {
            return None;
        }
        let lang = lang.split_whitespace().next().unwrap_or("").to_lowercase();
        Some((marker, run, lang))
    }

    fn is_close(t: &str, marker: char, open: usize) -> bool {
        !t.is_empty() && t.chars().all(|c| c == marker) && t.chars().count() >= open
    }

    let mut open: Option<Open> = None;
    let mut found: Option<(usize, usize, usize, usize)> = None; // open, body start, body end, outer end
    let mut offset = 0usize;
    for line in reply.split_inclusive('\n') {
        let line_start = offset;
        let line_end = offset + line.len();
        offset = line_end;
        let trimmed = line.trim_end_matches(['\n', '\r']).trim();
        match open {
            None => {
                if let Some((marker, run, lang)) = fence_open(trimmed) {
                    open = Some(Open {
                        marker,
                        run,
                        lang,
                        open_start: line_start,
                        body_start: line_end,
                    });
                }
            }
            Some(ref o) => {
                if is_close(trimmed, o.marker, o.run) {
                    if o.lang == FENCE_TAG {
                        found = Some((o.open_start, o.body_start, line_start, line_end));
                    }
                    open = None;
                }
            }
        }
    }

    let (outer_start, body_start, body_end, outer_end) = found?;
    let block = reply[body_start..body_end].trim_matches('\n');
    let analysis = format!("{}{}", &reply[..outer_start], &reply[outer_end..])
        .trim()
        .to_string();
    Some(Extracted { block, analysis })
}

/// The idea granularity the block schema allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdeaKind {
    Shared,
    Partial,
    Orphan,
}

impl IdeaKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Partial => "partial",
            Self::Orphan => "orphan",
        }
    }
}

/// One idea exactly as validated from the agent's block.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockIdea {
    pub id: String,
    pub kind: IdeaKind,
    pub title: String,
    pub summary: Option<String>,
    /// Source id → the one verbatim quote the agent attributes to it.
    pub quotes: BTreeMap<String, String>,
}

/// A schema-valid `zori-compare` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub sources: Vec<String>,
    pub ideas: Vec<BlockIdea>,
}

fn valid_idea_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 16
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn string_array(
    value: Option<&serde_json::Value>,
    what: &str,
    errors: &mut Vec<String>,
) -> Vec<String> {
    match value {
        Some(serde_json::Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item.as_str() {
                    Some(s) if !s.is_empty() => out.push(s.to_string()),
                    _ => errors.push(format!("{what}[{i}] must be a non-empty string")),
                }
            }
            out
        }
        Some(_) => {
            errors.push(format!("{what} must be an array of source ids"));
            Vec::new()
        }
        None => {
            errors.push(format!("missing `{what}`"));
            Vec::new()
        }
    }
}

/// Parse and validate a block against the source ids the compare prompt fed,
/// collecting every schema error rather than stopping at the first one. The
/// checks are deliberately mechanical: the skill owns judgement about what an
/// idea means, the server owns shape, source membership, kind/count agreement
/// and quote size.
pub fn parse(block: &str, expected_sources: &[String]) -> Result<Block, Vec<String>> {
    let value: serde_json::Value = match serde_json::from_str(block) {
        Ok(v) => v,
        Err(e) => return Err(vec![format!("block is not valid JSON: {e}")]),
    };
    let mut errors = Vec::new();
    let Some(obj) = value.as_object() else {
        return Err(vec!["block must be a JSON object".to_string()]);
    };

    match obj.get("version") {
        Some(v) if v.as_u64() == Some(1) => {}
        Some(_) => errors.push("version must be 1".to_string()),
        None => errors.push("missing `version` (must be 1)".to_string()),
    }

    let sources = string_array(obj.get("sources"), "sources", &mut errors);
    if !sources.is_empty() || !expected_sources.is_empty() {
        let actual: HashSet<&str> = sources.iter().map(String::as_str).collect();
        let expected: HashSet<&str> = expected_sources.iter().map(String::as_str).collect();
        if actual != expected {
            let missing: Vec<_> = expected_sources
                .iter()
                .filter(|s| !actual.contains(s.as_str()))
                .map(String::as_str)
                .collect();
            let extra: Vec<_> = sources
                .iter()
                .filter(|s| !expected.contains(s.as_str()))
                .map(String::as_str)
                .collect();
            let mut parts = Vec::new();
            if !missing.is_empty() {
                parts.push(format!("missing [{}]", missing.join(", ")));
            }
            if !extra.is_empty() {
                parts.push(format!("unknown [{}]", extra.join(", ")));
            }
            errors.push(format!(
                "sources must equal the fed dependency sections ({})",
                parts.join("; ")
            ));
        } else if sources != expected_sources {
            errors.push(format!(
                "sources must be in the fed order [{}]",
                expected_sources.join(", ")
            ));
        }
    }

    let ideas_value = match obj.get("ideas") {
        Some(serde_json::Value::Array(items)) => Some(items),
        Some(_) => {
            errors.push("ideas must be an array".to_string());
            None
        }
        None => {
            errors.push("missing `ideas`".to_string());
            None
        }
    };
    let empty = Vec::new();
    let items = ideas_value.unwrap_or(&empty);
    if ideas_value.is_some() && (items.is_empty() || items.len() > 60) {
        errors.push(format!(
            "ideas must contain 1–60 items (got {})",
            items.len()
        ));
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut ideas = Vec::new();
    for (position, item) in items.iter().enumerate() {
        let label = format!("ideas[{position}]");
        let Some(io) = item.as_object() else {
            errors.push(format!("{label} must be an object"));
            continue;
        };

        let id = match io.get("id").and_then(|v| v.as_str()) {
            Some(id) if valid_idea_id(id) => {
                if !seen_ids.insert(id.to_string()) {
                    errors.push(format!("{label}: duplicate idea id '{id}'"));
                }
                id.to_string()
            }
            Some(id) => {
                errors.push(format!("{label}: id '{id}' must match ^[a-z0-9-]{{1,16}}$"));
                format!("bad-{position}")
            }
            None => {
                errors.push(format!("{label}: missing string `id`"));
                format!("missing-{position}")
            }
        };

        let kind_text = io.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let kind = match kind_text {
            "shared" => Some(IdeaKind::Shared),
            "partial" => Some(IdeaKind::Partial),
            "orphan" => Some(IdeaKind::Orphan),
            "" => {
                errors.push(format!("{id}: missing string `kind`"));
                None
            }
            other => {
                errors.push(format!(
                    "{id}: kind must be shared|partial|orphan (got '{other}')"
                ));
                None
            }
        };

        let title = match io.get("title").and_then(|v| v.as_str()) {
            Some(title) if !title.trim().is_empty() => {
                if title.chars().count() > 80 {
                    errors.push(format!("{id}: title is over 80 characters"));
                }
                if title.contains(['\n', '\r']) {
                    errors.push(format!("{id}: title must be one line"));
                }
                title.to_string()
            }
            Some(_) => {
                errors.push(format!("{id}: title must be non-empty"));
                String::new()
            }
            None => {
                errors.push(format!("{id}: missing string `title`"));
                String::new()
            }
        };

        let summary = match io.get("summary") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => {
                if s.chars().count() > 240 {
                    errors.push(format!("{id}: summary is over 240 characters"));
                }
                Some(s.clone())
            }
            Some(_) => {
                errors.push(format!("{id}: summary must be a string"));
                None
            }
        };

        let mut quotes = BTreeMap::new();
        match io.get("quotes") {
            Some(serde_json::Value::Object(qs)) => {
                for (source, quote) in qs {
                    if !expected_sources.iter().any(|s| s == source) {
                        errors.push(format!("{id}: quote for unknown source '{source}'"));
                    }
                    match quote.as_str() {
                        Some(q) if !q.trim().is_empty() => {
                            if q.chars().count() > 400 {
                                errors.push(format!("{id}/{source}: quote is over 400 characters"));
                            }
                            quotes.insert(source.clone(), q.to_string());
                        }
                        Some(_) => errors.push(format!("{id}/{source}: quote is empty")),
                        None => errors.push(format!("{id}/{source}: quote must be a string")),
                    }
                }
            }
            Some(_) => {
                errors.push(format!("{id}: quotes must be an object keyed by source id"));
            }
            None => errors.push(format!("{id}: missing `quotes` object")),
        }

        if let Some(kind) = kind {
            let count = quotes.len();
            let total = expected_sources.len();
            let ok = match kind {
                IdeaKind::Shared => count == total,
                IdeaKind::Partial => count >= 2 && count < total,
                IdeaKind::Orphan => count == 1,
            };
            if !ok {
                let want = match kind {
                    IdeaKind::Shared => format!("one quote for every source ({total})"),
                    IdeaKind::Partial if total <= 2 => {
                        "impossible with two or fewer sources".to_string()
                    }
                    IdeaKind::Partial => format!("at least 2 and fewer than {total} quotes"),
                    IdeaKind::Orphan => "exactly 1 quote".to_string(),
                };
                errors.push(format!(
                    "{id}: kind '{}' does not match {count} quote(s); expected {want}",
                    kind.as_str()
                ));
            }
            ideas.push(BlockIdea {
                id,
                kind,
                title,
                summary,
                quotes,
            });
        }
    }

    if errors.is_empty() {
        Ok(Block { sources, ideas })
    } else {
        Err(errors)
    }
}

/// Which anchoring tier found the quote. `None` means the server could not
/// honestly place it in the source output.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnchorMatch {
    Exact,
    Normalized,
    Fuzzy,
    None,
}

/// The result of anchoring one quote. `start`/`end` are UTF-16 code units
/// into the original, untouched source output — the indexing JS strings use.
/// The byte positions are kept crate-visible for tests and diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct Anchor {
    pub match_kind: AnchorMatch,
    pub score: f64,
    pub start: Option<usize>,
    pub end: Option<usize>,
    pub(crate) byte_start: Option<usize>,
    pub(crate) byte_end: Option<usize>,
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn anchored(
    match_kind: AnchorMatch,
    score: f64,
    output: &str,
    byte_start: usize,
    byte_end: usize,
) -> Anchor {
    Anchor {
        match_kind,
        score,
        start: Some(utf16_len(&output[..byte_start])),
        end: Some(utf16_len(&output[..byte_end])),
        byte_start: Some(byte_start),
        byte_end: Some(byte_end),
    }
}

fn unanchored(score: f64) -> Anchor {
    Anchor {
        match_kind: AnchorMatch::None,
        score,
        start: None,
        end: None,
        byte_start: None,
        byte_end: None,
    }
}

fn zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{fe0f}'
    )
}

fn typography(ch: char) -> Option<&'static str> {
    match ch {
        '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{00ab}' | '\u{00bb}' | '\u{2033}' => Some("\""),
        '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{2032}' => Some("'"),
        '\u{2013}' | '\u{2014}' | '\u{2015}' | '\u{2212}' | '\u{2010}' | '\u{2011}' => Some("-"),
        '\u{2026}' => Some("..."),
        '\u{2192}' => Some("->"),
        '\u{2190}' => Some("<-"),
        '\u{21d2}' => Some("=>"),
        '\u{0451}' => Some("\u{0435}"),
        '\u{00a0}' | '\u{202f}' | '\u{2009}' => Some(" "),
        _ => None,
    }
}

fn line_marker_len(line: &str) -> usize {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= b.len() {
        return 0;
    }
    if b[i] == b'#' {
        let mut j = i;
        while j < b.len() && b[j] == b'#' && j - i < 7 {
            j += 1;
        }
        let hashes = j - i;
        if (1..=6).contains(&hashes) && j < b.len() && matches!(b[j], b' ' | b'\t') {
            while j < b.len() && matches!(b[j], b' ' | b'\t') {
                j += 1;
            }
            return j;
        }
        return 0;
    }
    if b[i] == b'>' {
        let mut j = i + 1;
        if j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        return j;
    }
    if matches!(b[i], b'-' | b'*' | b'+') && i + 1 < b.len() && matches!(b[i + 1], b' ' | b'\t') {
        let mut j = i + 1;
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        return j;
    }
    if b[i].is_ascii_digit() {
        let mut j = i;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j < b.len() && matches!(b[j], b'.' | b')') {
            j += 1;
            if j < b.len() && matches!(b[j], b' ' | b'\t') {
                while j < b.len() && matches!(b[j], b' ' | b'\t') {
                    j += 1;
                }
                return j;
            }
        }
    }
    0
}

fn mark_range(drop: &mut [bool], start: usize, end: usize) {
    let end = end.min(drop.len());
    for slot in drop.iter_mut().take(end).skip(start) {
        *slot = true;
    }
}

fn dropped_markdown_bytes(s: &str) -> Vec<bool> {
    let mut drop = vec![false; s.len() + 1];
    // Line-start markdown markers: headings, blockquotes, bullets and numbered
    // list markers. The text they introduce stays; only the marker is ignored.
    let mut line_start = 0usize;
    while line_start <= s.len() {
        let line_end = s[line_start..]
            .find('\n')
            .map(|n| line_start + n)
            .unwrap_or(s.len());
        let len = line_marker_len(&s[line_start..line_end]);
        if len > 0 {
            mark_range(&mut drop, line_start, line_start + len);
        }
        if line_end == s.len() {
            break;
        }
        line_start = line_end + 1;
    }

    // Inline links [text](url) normalize to their visible text.
    let b = s.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] != b'[' {
            i += 1;
            continue;
        }
        let mut close = i + 1;
        while close < b.len() && b[close] != b']' && b[close] != b'\n' {
            close += 1;
        }
        if close < b.len() && b[close] == b']' && close + 1 < b.len() && b[close + 1] == b'(' {
            let mut end = close + 2;
            let mut valid = true;
            while end < b.len() && b[end] != b')' {
                if b[end].is_ascii_whitespace() {
                    valid = false;
                    break;
                }
                end += 1;
            }
            if valid && end < b.len() && b[end] == b')' {
                drop[i] = true;
                mark_range(&mut drop, close, end + 1);
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }

    // Backslash-escaped ASCII punctuation normalizes to the punctuation.
    for i in 0..b.len().saturating_sub(1) {
        if b[i] == b'\\' && b[i + 1].is_ascii_punctuation() {
            drop[i] = true;
        }
    }
    drop
}

struct Normalized {
    text: String,
    /// Original byte index of each normalized char, in normalized-char order.
    map: Vec<usize>,
}

fn push_normalized(
    ch: char,
    original: usize,
    out: &mut String,
    map: &mut Vec<usize>,
    prev_space: &mut bool,
) {
    if ch.is_whitespace() {
        if !*prev_space {
            out.push(' ');
            map.push(original);
            *prev_space = true;
        }
    } else {
        out.push(ch);
        map.push(original);
        *prev_space = false;
    }
}

fn normalize(s: &str) -> Normalized {
    let dropped = dropped_markdown_bytes(s);
    let mut out = String::new();
    let mut map = Vec::new();
    let mut prev_space = true;
    for (i, ch) in s.char_indices() {
        if dropped.get(i).copied().unwrap_or(false) {
            continue;
        }
        if ch == '*' || ch == '`' || ch == '_' || zero_width(ch) {
            continue;
        }
        if ch == '|' {
            push_normalized(' ', i, &mut out, &mut map, &mut prev_space);
            continue;
        }
        if let Some(rep) = typography(ch) {
            for c in rep.chars() {
                push_normalized(c, i, &mut out, &mut map, &mut prev_space);
            }
            continue;
        }
        for c in ch.to_lowercase() {
            if let Some(rep) = typography(c) {
                for d in rep.chars() {
                    push_normalized(d, i, &mut out, &mut map, &mut prev_space);
                }
            } else {
                push_normalized(c, i, &mut out, &mut map, &mut prev_space);
            }
        }
    }
    while out.ends_with(' ') {
        out.pop();
        map.pop();
    }
    Normalized { text: out, map }
}

fn normalize_quote(quote: &str) -> String {
    let n = normalize(quote).text;
    n.trim_start_matches([' ', '"', '\'', '('])
        .trim_end_matches(|c| {
            matches!(
                c,
                ' ' | '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | ')'
            )
        })
        .to_string()
}

fn snap_output_span(output: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    let b = output.as_bytes();
    while start > 0 && matches!(b[start - 1], b'*' | b'`' | b'_') {
        start -= 1;
    }
    while end < b.len() && matches!(b[end], b'*' | b'`' | b'_') {
        end += 1;
    }
    (start, end)
}

impl Normalized {
    fn char_index_at_byte(&self, byte: usize) -> usize {
        self.text[..byte].chars().count()
    }

    /// Map a normalized byte span back to original byte offsets, then grow it
    /// over adjacent inline markdown delimiters so a highlight never strands
    /// one half of a backtick/emphasis pair.
    fn original_span(
        &self,
        output: &str,
        start_byte: usize,
        end_byte: usize,
    ) -> Option<(usize, usize)> {
        if end_byte <= start_byte || end_byte > self.text.len() {
            return None;
        }
        let start_char = self.char_index_at_byte(start_byte);
        let end_char = self.char_index_at_byte(end_byte);
        if end_char == 0 || end_char > self.map.len() {
            return None;
        }
        let first = *self.map.get(start_char)?;
        let last_orig = *self.map.get(end_char - 1)?;
        let last_len = output.get(last_orig..)?.chars().next()?.len_utf8();
        Some(snap_output_span(output, first, last_orig + last_len))
    }
}

#[derive(Debug, Clone)]
struct Token {
    text: String,
    start: usize,
    end: usize,
}

fn word_tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, ch) in text.char_indices() {
        let word = ch.is_alphanumeric() || ch == '_';
        match (start, word) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                out.push(Token {
                    text: text[s..i].to_string(),
                    start: s,
                    end: i,
                });
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(Token {
            text: text[s..].to_string(),
            start: s,
            end: text.len(),
        });
    }
    out
}

fn lcs_len(a: &[Token], b: &[Token]) -> usize {
    let mut dp = vec![0usize; b.len() + 1];
    for left in a {
        let mut diagonal = 0;
        for j in 1..=b.len() {
            let above = dp[j];
            if left.text == b[j - 1].text {
                dp[j] = diagonal + 1;
            } else {
                dp[j] = dp[j].max(dp[j - 1]);
            }
            diagonal = above;
        }
    }
    dp[b.len()]
}

fn number_runs(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut run = String::new();
    let mut flush = |run: &mut String| {
        let trimmed = run
            .trim_start_matches(|c: char| !(c.is_alphanumeric() || c == '_'))
            .trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '_'));
        if trimmed.chars().any(|c| c.is_ascii_digit()) {
            out.insert(trimmed.to_string());
        }
        run.clear();
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' || matches!(ch, '.' | ',' | ':' | '/' | '+' | '-') {
            run.push(ch);
        } else {
            flush(&mut run);
        }
    }
    flush(&mut run);
    out
}

fn elision_parts(quote: &str) -> Vec<String> {
    let quote = quote.replace("[...]", "...").replace("[…]", "...");
    let mut parts = Vec::new();
    let mut rest = quote.as_str();
    loop {
        let three = rest.find("...");
        let one = rest.find('…');
        let next = match (three, one) {
            (Some(a), Some(b)) => Some((a.min(b), if a <= b { 3 } else { '…'.len_utf8() })),
            (Some(a), None) => Some((a, 3)),
            (None, Some(b)) => Some((b, '…'.len_utf8())),
            (None, None) => None,
        };
        let Some((at, len)) = next else {
            break;
        };
        let part = rest[..at].trim();
        if !part.is_empty() {
            parts.push(part.to_string());
        }
        rest = &rest[at + len..];
    }
    let part = rest.trim();
    if !part.is_empty() {
        parts.push(part.to_string());
    }
    parts
}

fn exact_span(output: &str, quote: &str) -> Option<(usize, usize)> {
    if !quote.is_empty() {
        if let Some(pos) = output.find(quote) {
            return Some((pos, pos + quote.len()));
        }
    }
    let trimmed = quote.trim();
    if !trimmed.is_empty() && trimmed != quote {
        if let Some(pos) = output.find(trimmed) {
            return Some((pos, pos + trimmed.len()));
        }
    }
    None
}

/// Anchor one quote into one source output. The tiers are ordered deliberately:
/// exact text first, then typography/markdown/whitespace normalization, then a
/// bounded token-level fuzzy window. Fuzzy may forgive wording, never digits:
/// every number-like run in the quote must appear verbatim in the matched
/// window, so a changed version, count or hash is rejected instead of silently
/// highlighted.
pub fn anchor(quote: &str, output: &str) -> Anchor {
    if let Some((start, end)) = exact_span(output, quote) {
        return anchored(AnchorMatch::Exact, 1.0, output, start, end);
    }

    let source = normalize(output);
    let needle = normalize_quote(quote);
    if !needle.is_empty() {
        if let Some(pos) = source.text.find(&needle) {
            if let Some((start, end)) = source.original_span(output, pos, pos + needle.len()) {
                return anchored(AnchorMatch::Normalized, 1.0, output, start, end);
            }
        }
    }

    // An elided quote is several ordered fragments. The skill forbids this in
    // new output, but models do it often enough that the server must not
    // punish an otherwise faithful quote: every fragment must anchor in order,
    // and the reported span covers the first through the last fragment. This
    // is deliberately stricter than fuzzy matching — an invented tail has no
    // chance to pass merely because the opening words matched.
    let parts = elision_parts(quote);
    if parts.len() > 1 {
        let mut search_from = 0usize;
        let mut first_span = None;
        let mut last_span = None;
        let mut all_found = true;
        for part in &parts {
            let part_needle = normalize_quote(part);
            if part_needle.is_empty() {
                all_found = false;
                break;
            }
            let Some(relative) = source.text[search_from..].find(&part_needle) else {
                all_found = false;
                break;
            };
            let start = search_from + relative;
            let end = start + part_needle.len();
            let Some((orig_start, orig_end)) = source.original_span(output, start, end) else {
                all_found = false;
                break;
            };
            if first_span.is_none() {
                first_span = Some(orig_start);
            }
            last_span = Some(orig_end);
            search_from = end;
        }
        if all_found {
            if let (Some(start), Some(end)) = (first_span, last_span) {
                return anchored(AnchorMatch::Normalized, 1.0, output, start, end);
            }
        }
    }

    let quote_tokens = word_tokens(&needle);
    if quote_tokens.len() < 4 {
        return unanchored(0.0);
    }
    let source_tokens = word_tokens(&source.text);
    if source_tokens.is_empty()
        || quote_tokens.len().saturating_mul(source_tokens.len()) > 4_000_000
    {
        return unanchored(0.0);
    }

    let qlen = quote_tokens.len();
    let min_window = (qlen * 4).div_ceil(5);
    let max_window = (qlen * 6) / 5;
    let mut best: Option<(f64, usize, usize)> = None; // score, token start, token end-exclusive
    'starts: for start in 0..source_tokens.len() {
        let room = source_tokens.len() - start;
        if room < min_window {
            break;
        }
        for width in min_window..=max_window.min(room) {
            let window = &source_tokens[start..start + width];
            let matched = lcs_len(&quote_tokens, window);
            let mut score = matched as f64 / qlen as f64;
            if width > qlen {
                score *= qlen as f64 / width as f64;
            }
            let better = best
                .as_ref()
                .is_none_or(|(old, _, _)| score > *old + f64::EPSILON);
            if better {
                best = Some((score, start, start + width));
            }
        }
        if best
            .as_ref()
            .is_some_and(|(score, _, _)| *score >= 1.0 - f64::EPSILON)
        {
            break 'starts;
        }
    }

    let Some((score, first, last)) = best else {
        return unanchored(0.0);
    };
    let rounded = (score * 1000.0).round() / 1000.0;
    if score < 0.85 {
        return unanchored(rounded);
    }
    let span_start = source_tokens[first].start;
    let span_end = source_tokens[last - 1].end;
    let window_text = &source.text[span_start..span_end];
    let window_numbers = number_runs(window_text);
    let quote_numbers = number_runs(&needle);
    if quote_numbers
        .iter()
        .any(|number| !window_numbers.contains(number))
    {
        return unanchored(rounded);
    }
    if let Some((start, end)) = source.original_span(output, span_start, span_end) {
        return anchored(AnchorMatch::Fuzzy, rounded, output, start, end);
    }
    unanchored(rounded)
}

/// One quote the server could not anchor, rendered into the fix request.
#[derive(Debug, Clone, PartialEq)]
pub struct BadQuote {
    pub idea: String,
    pub title: String,
    pub source: String,
    pub text: String,
    /// Other fed sources where this exact/normalized text does appear. The
    /// nudge names them so the agent can move the quote instead of guessing.
    pub found_in: Vec<String>,
}

/// Why the compare block has to go back into the same session.
#[derive(Debug, Clone, PartialEq)]
pub enum FixRequest {
    /// The terminal reply carried no `zori-compare` block at all.
    NoBlock,
    /// The block was present but failed schema validation.
    Errors(Vec<String>),
    /// The block validated, but these quotes were not found verbatim.
    Quotes(Vec<BadQuote>),
}

/// The same-session repair message. For unanchored quotes this follows the
/// operator-approved wording exactly: name the idea, source and offending
/// quote; demand the FULL corrected block; and forbid rewriting ideas that
/// already anchored.
pub fn fix_instruction(request: &FixRequest) -> String {
    match request {
        FixRequest::NoBlock => concat!(
            "Your reply did not contain a ```zori-compare block. Reply with your full analysis ",
            "and exactly one FULL ```zori-compare block in the required schema. The block must ",
            "list every fed source and one verbatim quote per source that carries each idea."
        )
        .to_string(),
        FixRequest::Errors(errors) => {
            let mut s = String::from(
                "Your ```zori-compare block failed zori's validation. Reply with your full analysis \
                 and the FULL corrected ```zori-compare block. Validation errors:\n",
            );
            for error in errors {
                s.push_str("- ");
                s.push_str(error);
                s.push('\n');
            }
            s
        }
        FixRequest::Quotes(quotes) => {
            let mut s = String::from(
                "Your ```zori-compare block needs a fix. These quotes were not found verbatim in their source's output:\n",
            );
            for quote in quotes {
                s.push_str(&format!(
                    "- idea `{}` \"{}\", source `{}`: \"{}\"",
                    quote.idea, quote.title, quote.source, quote.text
                ));
                if !quote.found_in.is_empty() {
                    s.push_str(&format!(
                        " — this text is in `{}`, not in `{}`",
                        quote.found_in.join("`, `"),
                        quote.source
                    ));
                }
                s.push('\n');
            }
            s.push_str(
                "\nCopy each one character for character from the `# <source>` section it belongs to, \
                 or, if that source does not say it, drop the quote and change the idea's kind. \
                 Reply with your full analysis and the FULL corrected ```zori-compare block. \
                 Do not change ideas that were already anchored.",
            );
            s
        }
    }
}

/// The dependency ids whose outputs the compare prompt actually fed, in edge
/// order. A strict dependency is part of the compare surface even if it is
/// currently being refreshed; an optional dependency counts only when it
/// completed (or went stale after completing), because a failed best-effort
/// branch renders a placeholder and is not a source section.
pub fn source_ids(depends_on: &[String], state: &RunState) -> Vec<String> {
    depends_on
        .iter()
        .filter(|id| {
            state.nodes.get(*id).is_some_and(|n| {
                !n.optional
                    || (matches!(n.status, TaskStatus::Done | TaskStatus::Stale)
                        && !n.output.trim().is_empty())
            })
        })
        .cloned()
        .collect()
}

/// The wire shape of one quote in the resolved report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportQuote {
    pub source: String,
    pub text: String,
    #[serde(rename = "match")]
    pub match_kind: AnchorMatch,
    pub score: f64,
    pub start: Option<usize>,
    pub end: Option<usize>,
}

/// One resolved idea, quotes ordered in source order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportIdea {
    pub id: String,
    pub kind: IdeaKind,
    pub title: String,
    pub summary: Option<String>,
    pub quotes: Vec<ReportQuote>,
}

/// Source metrics kept from the old side-by-side Compare strip.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceMetrics {
    pub secs: u64,
    pub turns: usize,
    pub attempts: usize,
}

/// A source node's full current output and metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportSource {
    pub id: String,
    pub harness: String,
    pub model: Option<String>,
    pub status: TaskStatus,
    pub output: String,
    pub metrics: SourceMetrics,
}

/// How many repair rounds zori has sent into the compare node's session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportFixes {
    pub sent: u32,
    pub max: u32,
}

/// The compare report lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompareState {
    Ok,
    Partial,
    Invalid,
    Missing,
}

impl CompareState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Invalid => "invalid",
            Self::Missing => "missing",
        }
    }
}

/// The canonical response of `GET /api/runs/:id/compare/:node`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub run: String,
    pub node: String,
    pub status: TaskStatus,
    pub state: CompareState,
    pub error: Option<String>,
    pub turn: Option<usize>,
    pub analysis: String,
    pub sources: Vec<ReportSource>,
    pub ideas: Vec<ReportIdea>,
    pub unanchored: usize,
    pub fixes: ReportFixes,
    pub generated_at: u64,
}

fn metric_secs(node: &TaskNode, now: u64) -> u64 {
    if !node.attempts.is_empty() {
        return node
            .attempts
            .iter()
            .map(|span| {
                let end = span.execution_ended_at.or(span.ended_at).unwrap_or(now);
                end.saturating_sub(span.started_at)
            })
            .sum();
    }
    match (node.started_at, node.finished_at) {
        (Some(start), Some(end)) => end.saturating_sub(start),
        (Some(start), None) => now.saturating_sub(start),
        _ => 0,
    }
}

fn source_report(id: &str, node: &TaskNode, now: u64) -> ReportSource {
    ReportSource {
        id: id.to_string(),
        harness: node.harness.clone(),
        model: node.model.clone(),
        status: node.status,
        output: node.output.clone(),
        metrics: SourceMetrics {
            secs: metric_secs(node, now),
            turns: node.turns.len(),
            attempts: node.attempts.len(),
        },
    }
}

fn sort_ideas(ideas: Vec<ReportIdea>, source_order: &[String]) -> Vec<ReportIdea> {
    let mut shared = Vec::new();
    let mut partial = Vec::new();
    let mut orphan = Vec::new();
    for idea in ideas {
        match idea.kind {
            IdeaKind::Shared => shared.push(idea),
            IdeaKind::Partial => partial.push(idea),
            IdeaKind::Orphan => orphan.push(idea),
        }
    }
    partial.sort_by_key(|idea| std::cmp::Reverse(idea.quotes.len()));
    let mut out = shared;
    out.extend(partial);
    for source in source_order {
        let mut mine = Vec::new();
        let mut rest = Vec::new();
        for idea in orphan {
            if idea.quotes.first().is_some_and(|q| q.source == *source) {
                mine.push(idea);
            } else {
                rest.push(idea);
            }
        }
        out.extend(mine);
        orphan = rest;
    }
    out.extend(orphan);
    out
}

/// Recompute the resolved report from the node's transcript and the sources'
/// current outputs. This is the source of truth; `compare.json` on disk is
/// only a cache of this pure computation.
pub fn build_report(
    run_id: &str,
    node_id: &str,
    task: &Task,
    state: &RunState,
    generated_at: u64,
) -> Option<Report> {
    let node = state.nodes.get(node_id)?;
    let ids = source_ids(&task.depends_on, state);
    let sources: Vec<ReportSource> = ids
        .iter()
        .filter_map(|id| {
            state
                .nodes
                .get(id)
                .map(|n| source_report(id, n, generated_at))
        })
        .collect();

    let mut block_turn = None;
    let mut extracted = None;
    for (index, turn) in node.turns.iter().enumerate().rev() {
        if turn.role != Role::Agent {
            continue;
        }
        if let Some(ex) = extract(&turn.text) {
            block_turn = Some(index);
            extracted = Some(ex);
            break;
        }
    }

    let mut error = None;
    let mut report_state = CompareState::Missing;
    let mut analysis = String::new();
    let mut ideas = Vec::new();
    let mut unanchored = 0usize;

    if let Some(ex) = extracted {
        analysis = ex.analysis;
        if analysis.trim().is_empty() {
            // A fix reply is allowed to be only the corrected block. Keep the
            // newest earlier agent prose instead of letting the analysis pane
            // go blank; a block-bearing earlier reply contributes its own
            // prose with that block removed.
            let end = block_turn.unwrap_or(node.turns.len());
            for prior in node.turns[..end].iter().rev() {
                if prior.role != Role::Agent {
                    continue;
                }
                let prose = extract(&prior.text)
                    .map(|prior_ex| prior_ex.analysis)
                    .unwrap_or_else(|| prior.text.trim().to_string());
                if !prose.trim().is_empty() {
                    analysis = prose;
                    break;
                }
            }
        }
        match parse(ex.block, &ids) {
            Ok(block) => {
                let mut resolved = Vec::new();
                for idea in block.ideas {
                    let mut quotes = Vec::new();
                    for source in &ids {
                        let Some(text) = idea.quotes.get(source) else {
                            continue;
                        };
                        let output = state
                            .nodes
                            .get(source)
                            .map(|n| n.output.as_str())
                            .unwrap_or("");
                        let a = anchor(text, output);
                        if a.match_kind == AnchorMatch::None {
                            unanchored += 1;
                        }
                        quotes.push(ReportQuote {
                            source: source.clone(),
                            text: text.clone(),
                            match_kind: a.match_kind,
                            score: a.score,
                            start: a.start,
                            end: a.end,
                        });
                    }
                    resolved.push(ReportIdea {
                        id: idea.id,
                        kind: idea.kind,
                        title: idea.title,
                        summary: idea.summary,
                        quotes,
                    });
                }
                ideas = sort_ideas(resolved, &ids);
                report_state = if unanchored == 0 {
                    CompareState::Ok
                } else {
                    CompareState::Partial
                };
            }
            Err(errors) => {
                report_state = CompareState::Invalid;
                error = Some(errors.join("; "));
            }
        }
    }

    Some(Report {
        run: run_id.to_string(),
        node: node_id.to_string(),
        status: node.status,
        state: report_state,
        error,
        turn: block_turn,
        analysis,
        sources,
        ideas,
        unanchored,
        fixes: ReportFixes {
            sent: node.compare.as_ref().map(|c| c.fix_rounds).unwrap_or(0),
            max: MAX_COMPARE_FIXES,
        },
        generated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPIKE_IMPL: &str =
        include_str!("../tests/fixtures/compare-spike/harnesses-claude-pi-qwen.impl.json");
    const SPIKE_REVIEW: &str =
        include_str!("../tests/fixtures/compare-spike/harnesses-claude-pi-qwen.review.json");
    const SPIKE_ORCH: &str =
        include_str!("../tests/fixtures/compare-spike/orchestrator-recovery-plan.review.json");

    fn expected() -> Vec<String> {
        vec!["a".to_string(), "b".to_string()]
    }

    fn valid_block() -> String {
        r#"{
          "version": 1,
          "sources": ["a", "b"],
          "ideas": [
            {"id":"i1","kind":"shared","title":"Both say hello","summary":"same point",
             "quotes":{"a":"alpha one","b":"beta two"}}
          ]
        }"#
        .to_string()
    }

    #[test]
    fn extract_takes_the_last_block_and_removes_it_from_analysis() {
        let reply = "before\n```zori-compare\n{\"version\":1}\n```\nmiddle\n```zori-compare\n{\"version\":2}\n```\nafter";
        let ex = extract(reply).unwrap();
        assert_eq!(ex.block, "{\"version\":2}");
        assert_eq!(
            ex.analysis,
            "before\n```zori-compare\n{\"version\":1}\n```\nmiddle\nafter"
        );
    }

    #[test]
    fn extract_refuses_plain_and_unterminated_blocks() {
        assert!(extract("plain").is_none());
        assert!(extract("```json\n{}\n```").is_none());
        assert!(extract("```zori-compare\n{}").is_none());
    }

    #[test]
    fn parse_accepts_a_valid_block() {
        let block = parse(&valid_block(), &expected()).unwrap();
        assert_eq!(block.sources, expected());
        assert_eq!(block.ideas.len(), 1);
        assert_eq!(block.ideas[0].kind, IdeaKind::Shared);
    }

    #[test]
    fn parse_collects_source_kind_duplicate_and_count_errors() {
        let bad = r#"{
          "version": 2,
          "sources": ["a", "c"],
          "ideas": [
            {"id":"i1","kind":"partial","title":"x","quotes":{"a":"one","c":"two"}},
            {"id":"i1","kind":"orphan","title":"y","quotes":{"a":"one","b":"two"}}
          ]
        }"#;
        let errors = parse(bad, &expected()).unwrap_err();
        assert!(
            errors.iter().any(|e| e.contains("version must be 1")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("sources must equal")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("duplicate idea id")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("unknown source 'c'")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("kind 'partial'")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|e| e.contains("kind 'orphan'")),
            "{errors:?}"
        );
    }

    #[test]
    fn parse_rejects_missing_sources_and_bad_json() {
        assert!(parse("not json", &expected()).unwrap_err()[0].contains("not valid JSON"));
        let errors = parse(r#"{"version":1,"sources":["b","a"],"ideas":[{"id":"i1","kind":"shared","title":"x","quotes":{"a":"x","b":"y"}}]}"#, &expected()).unwrap_err();
        assert!(errors.iter().any(|e| e.contains("fed order")), "{errors:?}");
    }

    #[test]
    fn exact_anchor_uses_utf16_offsets() {
        let output = "— prefix 😀\nalpha quote here\nsuffix";
        let quote = "alpha quote here";
        let a = anchor(quote, output);
        assert_eq!(a.match_kind, AnchorMatch::Exact);
        let start = a.start.unwrap();
        let end = a.end.unwrap();
        assert_eq!(
            output.encode_utf16().collect::<Vec<_>>()[start..end].len(),
            quote.encode_utf16().count()
        );
        let byte_start = output.find(quote).unwrap();
        assert_eq!(start, output[..byte_start].encode_utf16().count());
    }

    #[test]
    fn normalized_anchor_maps_markdown_and_dash_back_to_original() {
        let output = "- **Cache** the catalog — every request\nnext";
        let quote = "cache the catalog - every request";
        let a = anchor(quote, output);
        assert_eq!(a.match_kind, AnchorMatch::Normalized, "{a:?}");
        let (s, e) = (a.byte_start.unwrap(), a.byte_end.unwrap());
        assert!(output[s..e].contains("Cache"));
        assert!(output[s..e].contains("—"));
        assert!(output[s..e].starts_with("**") || output[s..e].contains("**Cache"));
    }

    #[test]
    fn fuzzy_accepts_one_changed_word_and_rejects_large_rewording() {
        let output = "The operator wants a durable cache for every harness model list.";
        let close = "The operator wants a durable cache for each harness model list";
        let a = anchor(close, output);
        assert_eq!(a.match_kind, AnchorMatch::Fuzzy, "{a:?}");
        assert!(a.score >= 0.85);

        let different = "A completely unrelated sentence with several other words inside it";
        let rejected = anchor(different, output);
        assert_eq!(rejected.match_kind, AnchorMatch::None);
    }

    #[test]
    fn fuzzy_rejects_a_changed_number() {
        let output = "Every request re-runs model discovery; add a TTL cache (60s) per harness.";
        let quote = "Every request re-runs model discovery; add a TTL cache (61s) per harness";
        let a = anchor(quote, output);
        assert_eq!(a.match_kind, AnchorMatch::None, "{a:?}");
    }

    #[test]
    fn fixture_report_roundtrips_without_shape_drift() {
        let text = include_str!("../tests/fixtures/compare-report.json");
        let original: serde_json::Value = serde_json::from_str(text).unwrap();
        let report: Report = serde_json::from_str(text).unwrap();
        let encoded = serde_json::to_value(&report).unwrap();
        assert_eq!(encoded, original);
    }

    #[test]
    fn spike_fixture_quotes_anchor_at_the_spike_rate() {
        for (path, text, expected_total) in [
            ("harnesses-claude-pi-qwen.impl.json", SPIKE_IMPL, 44),
            ("harnesses-claude-pi-qwen.review.json", SPIKE_REVIEW, 47),
            ("orchestrator-recovery-plan.review.json", SPIKE_ORCH, 25),
        ] {
            let fixture: serde_json::Value = serde_json::from_str(text).unwrap();
            let reply = fixture["reply"].as_str().unwrap();
            let extracted = extract(reply).unwrap_or_else(|| panic!("no block in {path}"));
            let data: serde_json::Value = serde_json::from_str(extracted.block).unwrap();
            let sources: Vec<&serde_json::Value> =
                fixture["sources"].as_array().unwrap().iter().collect();
            let mut total = 0usize;
            let mut anchored_count = 0usize;
            let mut exact = 0usize;
            for idea in data["ideas"].as_array().unwrap() {
                for (source_id, quote) in idea["quotes"].as_object().unwrap() {
                    let source = sources
                        .iter()
                        .find(|s| s["id"].as_str() == Some(source_id))
                        .unwrap_or_else(|| panic!("unknown source {source_id} in {path}"));
                    let a = anchor(quote.as_str().unwrap(), source["output"].as_str().unwrap());
                    total += 1;
                    if a.match_kind != AnchorMatch::None {
                        anchored_count += 1;
                    }
                    if a.match_kind == AnchorMatch::Exact {
                        exact += 1;
                    }
                }
            }
            assert_eq!(total, expected_total, "fixture shape changed in {path}");
            assert_eq!(anchored_count, total, "anchoring regressed in {path}");
            assert_eq!(exact, total, "exact hit rate regressed in {path}");
        }
    }

    #[test]
    fn spike_nudge_drill_catches_all_five_planted_quotes_and_the_fix() {
        let text = SPIKE_REVIEW;
        let fixture: serde_json::Value = serde_json::from_str(text).unwrap();
        let sources: Vec<&serde_json::Value> =
            fixture["sources"].as_array().unwrap().iter().collect();
        let anchor_reply = |reply: &str| {
            let extracted = extract(reply).expect("drill reply has a block");
            let data: serde_json::Value = serde_json::from_str(extracted.block).unwrap();
            let mut bad = Vec::new();
            let mut total = 0usize;
            let mut wrong_source_matches = 0usize;
            for idea in data["ideas"].as_array().unwrap() {
                for (source_id, quote) in idea["quotes"].as_object().unwrap() {
                    let quote = quote.as_str().unwrap();
                    let output = |id: &str| {
                        sources
                            .iter()
                            .find(|s| s["id"].as_str() == Some(id))
                            .unwrap()["output"]
                            .as_str()
                            .unwrap()
                    };
                    total += 1;
                    if anchor(quote, output(source_id)).match_kind == AnchorMatch::None {
                        bad.push((idea["id"].as_str().unwrap().to_string(), source_id.clone()));
                        if sources.iter().any(|s| {
                            let other = s["id"].as_str().unwrap();
                            other != source_id
                                && matches!(
                                    anchor(quote, s["output"].as_str().unwrap()).match_kind,
                                    AnchorMatch::Exact | AnchorMatch::Normalized
                                )
                        }) {
                            wrong_source_matches += 1;
                        }
                    }
                }
            }
            (total, bad, wrong_source_matches)
        };

        let history = fixture["history"].as_array().unwrap();
        let draft = history
            .iter()
            .find(|h| {
                h["label"]
                    .as_str()
                    .unwrap()
                    .contains("draft with 5 realistic bad quotes")
            })
            .unwrap();
        let (total, bad, wrong_source_matches) = anchor_reply(draft["reply"].as_str().unwrap());
        assert_eq!(total, 47);
        assert_eq!(bad.len(), 5, "every planted bad quote is caught: {bad:?}");
        assert_eq!(
            wrong_source_matches, 1,
            "the wrong-source plant is identified"
        );

        let fixed = history
            .iter()
            .find(|h| h["label"].as_str().unwrap().contains("reply to the nudge"))
            .unwrap();
        let (_, bad, _) = anchor_reply(fixed["reply"].as_str().unwrap());
        assert!(
            bad.is_empty(),
            "the repaired drill anchors cleanly: {bad:?}"
        );
    }

    #[test]
    fn normalization_survives_the_spike_corruption_modes() {
        let output = "- **Ёлка** — cache “everything”   for 60 seconds
next line";
        for quote in [
            "ёлка - cache \"everything\" for 60 seconds",
            "  ЁЛКА   —   CACHE “everything” for 60 seconds  ",
            "- **Ёлка** — cache “everything”   for 60 seconds",
        ] {
            let a = anchor(quote, output);
            assert_ne!(a.match_kind, AnchorMatch::None, "{quote:?} failed: {a:?}");
        }
    }

    #[test]
    fn wrong_source_text_is_not_anchored_in_the_wrong_output() {
        let claude = "Cache the catalog result for 60 seconds keyed by harness id.";
        let pi = "I would memoize the model list per harness with a short expiry.";
        assert_eq!(anchor(claude, pi).match_kind, AnchorMatch::None);
        assert_eq!(anchor(pi, claude).match_kind, AnchorMatch::None);
    }

    #[test]
    fn fix_instruction_names_the_source_that_actually_has_the_quote() {
        let text = fix_instruction(&FixRequest::Quotes(vec![BadQuote {
            idea: "i10".into(),
            title: "Wrong source".into(),
            source: "claude".into(),
            text: "quoted text".into(),
            found_in: vec!["pi".into()],
        }]));
        assert!(
            text.contains("this text is in `pi`, not in `claude`"),
            "{text}"
        );
        assert!(
            text.contains("FULL corrected ```zori-compare block"),
            "{text}"
        );
    }
    fn spike_quotes() -> Vec<(&'static str, String, String, String)> {
        let mut out = Vec::new();
        for (fixture_name, text) in [
            ("harnesses-claude-pi-qwen.impl", SPIKE_IMPL),
            ("harnesses-claude-pi-qwen.review", SPIKE_REVIEW),
            ("orchestrator-recovery-plan.review", SPIKE_ORCH),
        ] {
            let fixture: serde_json::Value = serde_json::from_str(text).unwrap();
            let reply = fixture["reply"].as_str().unwrap();
            let extracted = extract(reply).unwrap();
            let data: serde_json::Value = serde_json::from_str(extracted.block).unwrap();
            for idea in data["ideas"].as_array().unwrap() {
                for (source_id, quote) in idea["quotes"].as_object().unwrap() {
                    let source = fixture["sources"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|s| s["id"].as_str() == Some(source_id))
                        .unwrap();
                    out.push((
                        fixture_name,
                        source_id.clone(),
                        source["output"].as_str().unwrap().to_string(),
                        quote.as_str().unwrap().to_string(),
                    ));
                }
            }
        }
        out
    }

    fn change_middle_word(quote: &str) -> String {
        let words: Vec<&str> = quote.split(' ').collect();
        let middle = words.len() / 2;
        words
            .iter()
            .enumerate()
            .map(|(i, word)| if i == middle { "ЗАМЕНА" } else { word })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn elide_middle(quote: &str) -> String {
        let words: Vec<&str> = quote.split(' ').collect();
        let keep = (words.len() * 2 / 5).max(2);
        format!(
            "{} … {}",
            words[..keep].join(" "),
            words[words.len().saturating_sub(keep)..].join(" ")
        )
    }

    fn change_first_number(quote: &str) -> Option<String> {
        let digit = quote.find(|c: char| c.is_ascii_digit())?;
        let end = quote[digit..]
            .find(|c: char| !c.is_ascii_digit())
            .map(|n| digit + n)
            .unwrap_or(quote.len());
        let number: u64 = quote[digit..end].parse().ok()?;
        Some(format!(
            "{}{}{}",
            &quote[..digit],
            number + 1,
            &quote[end..]
        ))
    }

    #[test]
    fn spike_corruption_benchmarks_do_not_regress() {
        let quotes = spike_quotes();
        assert_eq!(
            quotes.len(),
            116,
            "the three spike fixtures carry 116 quotes"
        );

        let normalization_safe = |q: &str| {
            q.replace('`', "")
                .replace("**", "")
                .replace('—', "-")
                .replace(['«', '»'], "\"")
                .replace('’', "'")
                .replace('ё', "е")
                .replace('→', "->")
                .replace(' ', "  ")
                .to_lowercase()
        };
        let mut anchored_safe = 0usize;
        let mut anchored_elided = 0usize;
        let mut elided_total = 0usize;
        let mut anchored_word = 0usize;
        let mut number_total = 0usize;
        let mut anchored_changed_number = 0usize;
        for (_, _, output, quote) in &quotes {
            if anchor(&normalization_safe(quote), output).match_kind != AnchorMatch::None {
                anchored_safe += 1;
            }
            let elided = elide_middle(quote);
            if elided != *quote {
                elided_total += 1;
                if anchor(&elided, output).match_kind != AnchorMatch::None {
                    anchored_elided += 1;
                }
            }
            if anchor(&change_middle_word(quote), output).match_kind != AnchorMatch::None {
                anchored_word += 1;
            }
            if let Some(changed) = change_first_number(quote) {
                if changed != *quote {
                    number_total += 1;
                    if anchor(&changed, output).match_kind != AnchorMatch::None {
                        anchored_changed_number += 1;
                    }
                }
            }
        }
        assert_eq!(
            anchored_safe,
            quotes.len(),
            "markdown/typography/whitespace/case corruption"
        );
        assert!(
            anchored_elided * 100 >= elided_total * 95,
            "middle-elision anchoring regressed: {anchored_elided}/{elided_total}"
        );
        assert!(
            anchored_word * 100 >= quotes.len() * 85,
            "one-word-change fuzzy anchoring regressed: {anchored_word}/{}",
            quotes.len()
        );
        assert_eq!(
            anchored_changed_number, 0,
            "a changed number must never fuzzy-anchor ({anchored_changed_number}/{number_total})"
        );
    }

    #[test]
    fn spike_quotes_never_anchor_in_the_wrong_source() {
        for (fixture_name, text) in [
            ("harnesses-claude-pi-qwen.impl", SPIKE_IMPL),
            ("harnesses-claude-pi-qwen.review", SPIKE_REVIEW),
            ("orchestrator-recovery-plan.review", SPIKE_ORCH),
        ] {
            let fixture: serde_json::Value = serde_json::from_str(text).unwrap();
            for (_, source_id, _, quote) in spike_quotes()
                .into_iter()
                .filter(|(name, _, _, _)| *name == fixture_name)
            {
                for source in fixture["sources"].as_array().unwrap() {
                    let other = source["id"].as_str().unwrap();
                    if other == source_id {
                        continue;
                    }
                    let a = anchor(&quote, source["output"].as_str().unwrap());
                    assert_eq!(
                        a.match_kind,
                        AnchorMatch::None,
                        "{fixture_name}: quote from {source_id} anchored in {other}: {a:?}\n{quote}"
                    );
                }
            }
        }
    }

    #[test]
    fn spike_deliberately_bad_quotes_are_rejected() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "harnesses-claude-pi-qwen.impl",
                "pi",
                "pi получает промпт через stdin, потому что аргументы с @ читаются как файлы",
            ),
            (
                "harnesses-claude-pi-qwen.impl",
                "pi",
                "The prompt goes through stdin, not as an argument.",
            ),
            (
                "harnesses-claude-pi-qwen.impl",
                "qwen-code",
                "Промпт идёт через stdin, а не аргументом.",
            ),
            (
                "harnesses-claude-pi-qwen.impl",
                "claude-code",
                "Эталон — харнесс opencode. Полная поддержка на его уровне означает",
            ),
            (
                "harnesses-claude-pi-qwen.impl",
                "claude-code",
                "довёл харнесс claude до коммита и живого smoke с Haiku",
            ),
            (
                "harnesses-claude-pi-qwen.impl",
                "qwen-code",
                "stream-json есть, resume по id есть, модель через -m",
            ),
            (
                "harnesses-claude-pi-qwen.review",
                "pi-review",
                "Парсер принимал agent_end за окончание работы, а pi мог продолжать",
            ),
            (
                "harnesses-claude-pi-qwen.review",
                "claude-code-review",
                "тесты 236+3 зелёные",
            ),
            (
                "orchestrator-recovery-plan.review",
                "recovery-review",
                "A child process holding stdin made zori record a timeout instead of exit code 7.",
            ),
            (
                "orchestrator-recovery-plan.review",
                "scheduler-review",
                "All 93 checks passed using bundled Node v22.23.5.",
            ),
            (
                "orchestrator-recovery-plan.review",
                "scheduler-review",
                "The code is sound and it deliberately departs from accepted decisions D3 and D6.",
            ),
        ];
        let fixtures = [
            ("harnesses-claude-pi-qwen.impl", SPIKE_IMPL),
            ("harnesses-claude-pi-qwen.review", SPIKE_REVIEW),
            ("orchestrator-recovery-plan.review", SPIKE_ORCH),
        ];
        for (fixture_name, source_id, quote) in cases {
            let (_, text) = fixtures
                .iter()
                .find(|(name, _)| name == fixture_name)
                .unwrap();
            let fixture: serde_json::Value = serde_json::from_str(text).unwrap();
            let source = fixture["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"].as_str() == Some(*source_id))
                .unwrap();
            let a = anchor(quote, source["output"].as_str().unwrap());
            assert_eq!(
                a.match_kind,
                AnchorMatch::None,
                "bad quote anchored in {source_id}: {quote} -> {a:?}"
            );
        }
    }
}
