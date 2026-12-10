use std::sync::LazyLock;

use rezel_common::{CodePoint, ParseError};
use rezel_lr::{
    ContextTracker, ContextValue, ExternalTokenizer, ExternalTokenizerStart, InputStream, Stack,
    TokenizerFlags,
};

use crate::terms;

const NEWLINE: u32 = 10;
const CARRIAGE_RETURN: u32 = 13;
const SPACE: u32 = 32;
const TAB: u32 = 9;
const SLASH: u32 = 47;
const ASTERISK: u32 = 42;
const CLOSE_PAREN: u32 = 41;
const CLOSE_BRACE: u32 = 125;
const OPEN_BRACKET: u32 = 91;
const LESS_THAN: u32 = 60;
const MINUS: u32 = 45;

static BOOLEAN_CONTEXTS: LazyLock<[ContextValue; 2]> =
    LazyLock::new(|| [ContextValue::new(false), ContextValue::new(true)]);
const SEMICOLON_PREDECESSOR_TERMS: [u16; 15] = [
    terms::IncDecOp,
    terms::identifier,
    terms::Rune,
    terms::String,
    terms::Number,
    terms::predeclaredBool,
    terms::predeclaredNil,
    terms::_break,
    terms::_continue,
    terms::_return,
    terms::fallthrough,
    terms::closeParen,
    terms::closeBracket,
    terms::typeCloseBracket,
    terms::closeBrace,
];
const SEMICOLON_PREDECESSOR_TABLE_LEN: usize = term_table_len(&SEMICOLON_PREDECESSOR_TERMS);
static SEMICOLON_PREDECESSORS: [bool; SEMICOLON_PREDECESSOR_TABLE_LEN] = {
    let mut predecessors = [false; SEMICOLON_PREDECESSOR_TABLE_LEN];
    let mut index = 0;
    while index < SEMICOLON_PREDECESSOR_TERMS.len() {
        let term = SEMICOLON_PREDECESSOR_TERMS[index];
        predecessors[term as usize] = true;
        index += 1;
    }
    predecessors
};

const fn term_table_len(terms: &[u16]) -> usize {
    let mut maximum = 0_u16;
    let mut index = 0;
    while index < terms.len() {
        let term = terms[index];
        if term > maximum {
            maximum = term;
        }
        index += 1;
    }
    maximum as usize + 1
}

const SEMICOLON_START: ExternalTokenizerStart = ExternalTokenizerStart::NONE
    .with_ascii(b'\n')
    .with_ascii(b'\r')
    .with_ascii(b' ')
    .with_ascii(b'\t')
    .with_ascii(b'/')
    .with_ascii(b')')
    .with_ascii(b'}')
    .with_end();

pub(crate) static SEMICOLON: ExternalTokenizer = ExternalTokenizer::new(
    scan_semicolon,
    TokenizerFlags {
        contextual: true,
        fallback: false,
        extend: false,
    },
)
.with_start(SEMICOLON_START);

pub(crate) static TYPE_CLOSE_BRACKET: ExternalTokenizer = ExternalTokenizer::new(
    scan_type_close_bracket,
    TokenizerFlags {
        contextual: false,
        fallback: false,
        extend: true,
    },
)
.with_start(ExternalTokenizerStart::NONE.with_ascii(b']'));

const INDEX_TYPE_START: ExternalTokenizerStart = ExternalTokenizerStart::NONE
    .with_ascii(b'[')
    .with_ascii(b'<')
    .with_ascii(b'c')
    .with_ascii(b'f')
    .with_ascii(b'i')
    .with_ascii(b'm')
    .with_ascii(b's');

pub(crate) static INDEX_TYPE: ExternalTokenizer = ExternalTokenizer::new(
    scan_index_type,
    TokenizerFlags {
        contextual: false,
        fallback: false,
        extend: true,
    },
)
.with_start(INDEX_TYPE_START);

pub(crate) static TRACK_TOKENS: ContextTracker =
    ContextTracker::new(start_context, None, None, hash_context)
        .with_context_only_shift(shift_context);

fn scan_semicolon(input: &mut InputStream, stack: &Stack) -> Result<(), ParseError> {
    let context = stack.context_same_identity(&BOOLEAN_CONTEXTS[1]);
    if inserts_semicolon(input, context) {
        input.accept_token(terms::insertedSemi)?;
    }
    Ok(())
}

fn scan_type_close_bracket(input: &mut InputStream, _: &Stack) -> Result<(), ParseError> {
    // An element type or a declaration signature must follow before an
    // inserted semicolon. The regular bracket still closes a complete type.
    let _ = input.advance(1);
    if !inserts_semicolon(input, true) {
        input.accept_token(terms::typeCloseBracket)?;
    }
    Ok(())
}

fn inserts_semicolon(input: &InputStream, context: bool) -> bool {
    let next = input.next().map(CodePoint::as_u32);
    if matches!(next, Some(SPACE | TAB | SLASH)) {
        return scan_semicolon_lookahead(input, context);
    }
    let line_end = matches!(next, None | Some(NEWLINE | CARRIAGE_RETURN));
    let closing_delimiter = matches!(next, Some(CLOSE_PAREN | CLOSE_BRACE));
    context && line_end || closing_delimiter
}

fn scan_index_type(input: &mut InputStream, stack: &Stack) -> Result<(), ParseError> {
    if !stack.can_shift(terms::indexTypeStart) {
        return Ok(());
    }
    let starts = {
        let mut lookahead = input.lookahead().map(CodePoint::as_u32).peekable();
        match lookahead.peek().copied() {
            Some(OPEN_BRACKET) => true,
            Some(LESS_THAN) => starts_receive_channel_type(&mut lookahead),
            Some(_) => starts_type_keyword(&mut lookahead),
            None => false,
        }
    };
    if starts {
        input.accept_token(terms::indexTypeStart)?;
    }
    Ok(())
}

fn starts_type_keyword(input: &mut std::iter::Peekable<impl Iterator<Item = u32>>) -> bool {
    match input.peek().copied() {
        Some(next) if next == u32::from(b'c') => next_word_is(input, b"chan"),
        Some(next) if next == u32::from(b'f') => next_word_is(input, b"func"),
        Some(next) if next == u32::from(b'i') => next_word_is(input, b"interface"),
        Some(next) if next == u32::from(b'm') => next_word_is(input, b"map"),
        Some(next) if next == u32::from(b's') => next_word_is(input, b"struct"),
        _ => false,
    }
}

fn starts_receive_channel_type(input: &mut std::iter::Peekable<impl Iterator<Item = u32>>) -> bool {
    if input.next() != Some(LESS_THAN) || input.next() != Some(MINUS) {
        return false;
    }
    skip_go_trivia(input) && next_word_is(input, b"chan")
}

fn next_word_is(
    input: &mut std::iter::Peekable<impl Iterator<Item = u32>>,
    expected: &[u8],
) -> bool {
    for &byte in expected {
        if input.next() != Some(u32::from(byte)) {
            return false;
        }
    }
    input.peek().copied().is_none_or(|next| {
        let is_ascii_alphanumeric =
            u8::try_from(next).is_ok_and(|next| next.is_ascii_alphanumeric());
        next < 128 && next != u32::from(b'_') && !is_ascii_alphanumeric
    })
}

fn skip_go_trivia(input: &mut std::iter::Peekable<impl Iterator<Item = u32>>) -> bool {
    loop {
        while matches!(
            input.peek().copied(),
            Some(SPACE | TAB | NEWLINE | CARRIAGE_RETURN)
        ) {
            input.next();
        }
        if input.peek() != Some(&SLASH) {
            return true;
        }
        input.next();
        match input.next() {
            Some(SLASH) => {
                for next in input.by_ref() {
                    if matches!(next, NEWLINE | CARRIAGE_RETURN) {
                        break;
                    }
                }
            }
            Some(ASTERISK) => {
                let mut closed = false;
                while let Some(next) = input.next() {
                    if next == ASTERISK && input.peek() == Some(&SLASH) {
                        input.next();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return false;
                }
            }
            _ => return true,
        }
    }
}

fn scan_semicolon_lookahead(input: &InputStream, context: bool) -> bool {
    let chunk = input.identity_lookahead_chunk();
    let remaining = u32::from(input.end() - input.position());
    if u32::try_from(chunk.len()) == Ok(remaining) {
        let mut encountered_non_ascii = false;
        let should_insert = {
            let ascii = chunk.iter().copied().map_while(|byte| {
                if byte.is_ascii() {
                    Some(u32::from(byte))
                } else {
                    encountered_non_ascii = true;
                    None
                }
            });
            scan_semicolon_lookahead_from(&mut ascii.peekable(), context)
        };
        if !encountered_non_ascii {
            return should_insert;
        }
    }

    let mut lookahead = input.lookahead().map(CodePoint::as_u32).peekable();
    scan_semicolon_lookahead_from(&mut lookahead, context)
}

fn scan_semicolon_lookahead_from(
    lookahead: &mut std::iter::Peekable<impl Iterator<Item = u32>>,
    context: bool,
) -> bool {
    loop {
        while matches!(lookahead.peek().copied(), Some(SPACE | TAB)) {
            lookahead.next();
        }
        let Some(next) = lookahead.next() else {
            return context;
        };
        if matches!(next, NEWLINE | CARRIAGE_RETURN) {
            return context;
        }
        if next == SLASH && lookahead.peek() == Some(&SLASH) {
            return context;
        }
        if next == SLASH && lookahead.peek() == Some(&ASTERISK) {
            lookahead.next();
            if scan_block_comment(lookahead) {
                return context;
            }
            continue;
        }
        return matches!(next, CLOSE_PAREN | CLOSE_BRACE);
    }
}

fn scan_block_comment(input: &mut std::iter::Peekable<impl Iterator<Item = u32>>) -> bool {
    loop {
        let Some(next) = input.next() else {
            return true;
        };
        if matches!(next, NEWLINE | CARRIAGE_RETURN) {
            return true;
        }
        if next == ASTERISK && input.peek() == Some(&SLASH) {
            input.next();
            return false;
        }
    }
}

fn start_context() -> ContextValue {
    boolean_context(false)
}

// Context transitions are fallible at the shared runtime boundary even though
// this particular transition is total.
#[allow(clippy::unnecessary_wraps)]
fn shift_context(
    context: &ContextValue,
    term: u16,
) -> Result<Option<(ContextValue, u64)>, ParseError> {
    if term == terms::space {
        return Ok(None);
    }
    let next_value = is_semicolon_predecessor(term);
    let next = &BOOLEAN_CONTEXTS[usize::from(next_value)];
    if context.same_identity(next) {
        return Ok(None);
    }
    Ok(Some((next.clone(), u64::from(next_value))))
}

fn boolean_context(value: bool) -> ContextValue {
    BOOLEAN_CONTEXTS[usize::from(value)].clone()
}

fn is_semicolon_predecessor(term: u16) -> bool {
    SEMICOLON_PREDECESSORS
        .get(usize::from(term))
        .copied()
        .unwrap_or(false)
}

fn hash_context(context: &ContextValue) -> u64 {
    u64::from(context.same_identity(&BOOLEAN_CONTEXTS[1]))
}

#[cfg(test)]
mod tests {
    use super::scan_semicolon_lookahead_from;

    fn should_insert(source: &str, context: bool) -> bool {
        let mut input = source.chars().map(u32::from).peekable();
        scan_semicolon_lookahead_from(&mut input, context)
    }

    #[test]
    fn semicolon_lookahead_preserves_comment_and_delimiter_boundaries() {
        assert!(should_insert("  \nnext", true));
        assert!(!should_insert("  \nnext", false));
        assert!(should_insert(" // comment", true));
        assert!(should_insert(" /* same line */ )", false));
        assert!(!should_insert(" /* same line */ next", true));
        assert!(should_insert(" /* line\nbreak */ next", true));
    }
}
