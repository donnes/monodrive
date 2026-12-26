//! Code split into the syntax kinds `app/palettes.blood` colors, computed off
//! the UI thread so theme or palette changes need no new read.

use std::path::Path;
use std::sync::OnceLock;
use syntect::easy::ScopeRangeIterator;
use syntect::highlighting::ScopeSelectors;
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// Beyond this, text stays plain: coloring walks the whole of it.
const LIMIT: usize = 512 * 1024;
const MAX_LINES: usize = 200_000;

/// Indices into `Swatch.syntax` in `app/palettes.blood`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyntaxKind {
    Keyword = 0,
    Callable = 1,
    String = 2,
    Type = 3,
    Tag = 4,
    Number = 5,
    Comment = 6,
    Property = 7,
    Meta = 8,
    Invalid = 9,
    Heading = 10,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColorSpan {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) kind: u8,
}

const KINDS: &[(&str, Option<SyntaxKind>)] = &[
    ("comment", Some(SyntaxKind::Comment)),
    (
        "string, markup.raw, support.constant.property-value",
        Some(SyntaxKind::String),
    ),
    (
        "constant.numeric, keyword.other.unit",
        Some(SyntaxKind::Number),
    ),
    (
        "constant.language, variable.language",
        Some(SyntaxKind::Keyword),
    ),
    ("keyword, storage", Some(SyntaxKind::Keyword)),
    ("keyword.operator", None),
    (
        "entity.name.function, support.function, variable.function",
        Some(SyntaxKind::Callable),
    ),
    (
        "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, \
         entity.name.trait, entity.name.interface, entity.name.namespace, \
         entity.name.table, entity.other.inherited-class, support.type, support.class",
        Some(SyntaxKind::Type),
    ),
    ("entity.name.tag", Some(SyntaxKind::Tag)),
    (
        "entity.other.attribute-name, variable.other.member, variable.other.property, \
         support.type.property-name, meta.object-literal.key, meta.mapping.key string",
        Some(SyntaxKind::Property),
    ),
    (
        "meta.annotation, meta.attribute, meta.decorator, meta.preprocessor",
        Some(SyntaxKind::Meta),
    ),
    ("invalid", Some(SyntaxKind::Invalid)),
    ("markup.heading", Some(SyntaxKind::Heading)),
];

fn syntaxes() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(two_face::syntax::extra_newlines)
}

fn kinds() -> &'static [(ScopeSelectors, Option<SyntaxKind>)] {
    static KINDS_PARSED: OnceLock<Vec<(ScopeSelectors, Option<SyntaxKind>)>> = OnceLock::new();
    KINDS_PARSED.get_or_init(|| {
        KINDS
            .iter()
            .map(|(selector, kind)| (selector.parse().expect("a valid selector"), *kind))
            .collect()
    })
}

fn alias(name: &str) -> &str {
    match name {
        "jsx" => "tsx",
        "mjs" | "cjs" => "js",
        "jsonc" => "json",
        "shell" | "console" | "zsh" => "sh",
        other => other,
    }
}

fn resolve_syntax<'a>(
    set: &'a SyntaxSet,
    text: &str,
    name: &str,
    is_env: bool,
) -> Option<&'a SyntaxReference> {
    if is_env {
        return set.find_syntax_by_name("DotENV");
    }
    let path = Path::new(name);
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    set.find_syntax_by_extension(name)
        .or_else(|| set.find_syntax_by_extension(alias(&extension)))
        .or_else(|| {
            text.lines()
                .next()
                .and_then(|first| set.find_syntax_by_first_line(first))
        })
}

/// Highlights up to `MAX_LINES` of `text` using the grammar for `name` (or
/// DotENV when `is_env`), returning a compact binary buffer:
/// `[line_count: u32_le, (span_count: u32_le, (start: u32_le, end: u32_le, kind: u8)*)*]`.
pub(crate) fn encode_lines(text: &str, name: &str, is_env: bool) -> Vec<u8> {
    let syntax = resolve_syntax(syntaxes(), text, name, is_env);
    let mut out = Vec::with_capacity(4 + (text.len() / 8).min(65_536));
    out.extend_from_slice(&0u32.to_le_bytes());
    if syntax.is_none() || text.len() > LIMIT {
        return out;
    }
    let mut count = 0u32;
    each_line(text, syntax, |_, _, spans| {
        if count as usize >= MAX_LINES {
            return;
        }
        count += 1;
        out.extend_from_slice(&(spans.len() as u32).to_le_bytes());
        for span in spans {
            out.extend_from_slice(&(span.start as u32).to_le_bytes());
            out.extend_from_slice(&(span.end as u32).to_le_bytes());
            out.push(span.kind);
        }
    });
    out[..4].copy_from_slice(&count.to_le_bytes());
    out
}

/// Colors a Markdown fenced code block over the whole of `text`.
pub(crate) fn fence(text: &str, info: &str) -> Vec<ColorSpan> {
    let tag = info
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{'))
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let syntax = (!tag.is_empty())
        .then(|| syntaxes().find_syntax_by_token(alias(&tag)))
        .flatten();
    let mut all = Vec::new();
    each_line(text, syntax, |start, _, spans| {
        all.extend(spans.into_iter().map(|s| ColorSpan {
            start: start + s.start,
            end: start + s.end,
            kind: s.kind,
        }));
    });
    all
}

fn each_line(
    text: &str,
    syntax: Option<&SyntaxReference>,
    mut each: impl FnMut(usize, &str, Vec<ColorSpan>),
) {
    let set = syntaxes();
    let mut parser = syntax
        .filter(|_| text.len() <= LIMIT)
        .map(|syntax| (ParseState::new(syntax), ScopeStack::new()));
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\n', '\r']);
        let spans = match &mut parser {
            Some((state, stack)) => colored(line, stripped.len(), state, stack, set),
            None => Vec::new(),
        };
        each(start, stripped, spans);
        start += line.len();
    }
}

fn colored(
    line: &str,
    end: usize,
    state: &mut ParseState,
    stack: &mut ScopeStack,
    set: &SyntaxSet,
) -> Vec<ColorSpan> {
    let owned;
    let line = if line.ends_with('\n') {
        line
    } else {
        owned = format!("{line}\n");
        &owned
    };
    let Ok(ops) = state.parse_line(line, set) else {
        return Vec::new();
    };
    let mut spans: Vec<ColorSpan> = Vec::new();
    for (range, op) in ScopeRangeIterator::new(&ops, line) {
        if stack.apply(op).is_err() {
            break;
        }
        let range = range.start..range.end.min(end);
        if range.is_empty() {
            continue;
        }
        let Some(kind) = kind_of(stack) else {
            continue;
        };
        let kind = kind as u8;
        match spans.last_mut() {
            Some(last) if last.kind == kind && last.end == range.start => {
                last.end = range.end;
            }
            _ => spans.push(ColorSpan {
                start: range.start,
                end: range.end,
                kind,
            }),
        }
    }
    spans
}

fn kind_of(stack: &ScopeStack) -> Option<SyntaxKind> {
    let scopes = stack.as_slice();
    kinds()
        .iter()
        .filter_map(|(selector, kind)| Some((selector.does_match(scopes)?, *kind)))
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .and_then(|(_, kind)| kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> Vec<Vec<ColorSpan>> {
        let mut at = 0usize;
        let u32_le = |at: &mut usize| {
            let v = u32::from_le_bytes(bytes[*at..*at + 4].try_into().unwrap());
            *at += 4;
            v as usize
        };
        let lines = u32_le(&mut at);
        let mut out = Vec::with_capacity(lines);
        for _ in 0..lines {
            let count = u32_le(&mut at);
            let mut spans = Vec::with_capacity(count);
            for _ in 0..count {
                let start = u32_le(&mut at);
                let end = u32_le(&mut at);
                let kind = bytes[at];
                at += 1;
                spans.push(ColorSpan { start, end, kind });
            }
            out.push(spans);
        }
        out
    }

    fn kinds_in(text: &str, name: &str) -> Vec<ColorSpan> {
        decode(&encode_lines(text, name, false))
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    #[test]
    fn colors_cover_the_line_without_its_ending() {
        let lines = decode(&encode_lines("fn a() {}\r\nlet b = 1;", "a.rs", false));
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0][0],
            ColorSpan {
                start: 0,
                end: 2,
                kind: SyntaxKind::Keyword as u8
            }
        );
        assert!(lines[0].iter().all(|s| s.end <= 9));
        assert_eq!(
            lines[1][0],
            ColorSpan {
                start: 0,
                end: 3,
                kind: SyntaxKind::Keyword as u8
            }
        );
    }

    #[test]
    fn a_syntax_comes_from_the_name_or_the_extension() {
        assert_eq!(
            kinds_in("FROM alpine", "Dockerfile")[0].kind,
            SyntaxKind::Keyword as u8
        );
        assert_eq!(
            kinds_in("const a = 1", "a.tsx")[0].kind,
            SyntaxKind::Keyword as u8
        );
        assert_eq!(
            kinds_in("// a", "a.jsonc")[0].kind,
            SyntaxKind::Comment as u8
        );
        assert_eq!(
            decode(&encode_lines("export A=1", ".env", true))[0][0].kind,
            SyntaxKind::Keyword as u8
        );
        assert!(kinds_in("const a = 1", "a.unknownext").is_empty());
        let script = decode(&encode_lines(
            "#!/usr/bin/env julia\nif true end",
            "cli",
            false,
        ));
        assert_eq!(script[1][0].kind, SyntaxKind::Keyword as u8);
    }
}
