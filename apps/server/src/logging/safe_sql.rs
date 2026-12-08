//! Rebuild only the reviewed SQLite sessions query.

pub(crate) const SQL: &str =
    "select `payload` from `sessions` where `id` = ? and `last_activity` >= ?";
use std::sync::LazyLock;

use sqlparser::{
    dialect::SQLiteDialect,
    parser::Parser,
    tokenizer::{Token, Tokenizer},
};

pub(crate) const HIDDEN: &str = "[SQL_REDACTED]";

fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut tokens = Tokenizer::new(&SQLiteDialect {}, text).tokenize().ok()?;
    tokens.retain(|t| !matches!(t, Token::Whitespace(_)));
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    Some(tokens)
}

static SHAPE: LazyLock<Option<Vec<Token>>> = LazyLock::new(|| tokens(SQL));

/// Emit a trusted template or a fixed marker. Never re-emit caller-provided SQL.
pub(crate) fn statement(input: &str) -> &'static str {
    if input.len() > 4096 {
        return HIDDEN;
    }
    let Some(actual) = tokens(input) else {
        return HIDDEN;
    };
    let Some(shape) = SHAPE.as_ref() else {
        return HIDDEN;
    };
    let approved = actual.len() == shape.len()
        && actual.iter().zip(shape.iter()).all(|(a, b)| match (a, b) {
            (Token::SingleQuotedString(_) | Token::Number(..), Token::Placeholder(_)) => true,
            (Token::Word(a), Token::Word(b)) => {
                a.value.eq_ignore_ascii_case(&b.value)
                    && (a.quote_style == b.quote_style || b.quote_style.is_some())
            }
            _ => a == b,
        });
    if approved
        && Parser::new(&SQLiteDialect {})
            .with_tokens(actual)
            .parse_statements()
            .is_ok_and(|stmts| stmts.len() == 1)
    {
        SQL
    } else {
        HIDDEN
    }
}

pub(crate) fn from_error_message(message: &str) -> Option<&'static str> {
    let text = message
        .strip_prefix("no such table: sessions (Connection: sqlite, Driver: SQLite, SQL: ")?
        .strip_suffix(')')?;
    Some(statement(text))
}
