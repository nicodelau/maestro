use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CmpOp {
    Eq,
    Ne,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Literal {
    Bool(bool),
    Int(i64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhenExpr {
    Cmp {
        path: Vec<String>,
        op: CmpOp,
        literal: Literal,
    },
}

impl FromStr for WhenExpr {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        parse_when(s)
    }
}

/// Parses a `when` guard expression:
/// `${<step>.<campo>} (==|!=) (true|false|<int>|"<str>")`.
pub fn parse_when(input: &str) -> std::result::Result<WhenExpr, String> {
    let trimmed = input.trim();
    let Some(after_open) = trimmed.strip_prefix("${") else {
        return Err("when expression must start with '${<step>.<field>}'".to_owned());
    };
    let Some((inner, after_close)) = after_open.split_once('}') else {
        return Err("when expression is missing closing '}'".to_owned());
    };

    let path: Vec<String> = inner.split('.').map(str::to_owned).collect();
    if path.len() < 2 || path.iter().any(|seg| !is_valid_path_segment(seg)) {
        return Err(format!(
            "invalid reference '${{{inner}}}': expected '${{<step>.<field>}}'"
        ));
    }

    let rest = after_close.trim_start();
    let (op, rhs) = if let Some(r) = rest.strip_prefix("==") {
        (CmpOp::Eq, r.trim())
    } else if let Some(r) = rest.strip_prefix("!=") {
        (CmpOp::Ne, r.trim())
    } else {
        return Err("expected '==' or '!=' operator in when expression".to_owned());
    };

    let literal = parse_literal(rhs)?;
    Ok(WhenExpr::Cmp { path, op, literal })
}

fn is_valid_path_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_literal(rhs: &str) -> std::result::Result<Literal, String> {
    if rhs == "true" {
        return Ok(Literal::Bool(true));
    }
    if rhs == "false" {
        return Ok(Literal::Bool(false));
    }
    if let Some(inner) = rhs.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let unescaped = parse_quoted_string(inner)?;
        return Ok(Literal::Str(unescaped));
    }
    if is_integer_literal(rhs) {
        if let Ok(n) = rhs.parse::<i64>() {
            return Ok(Literal::Int(n));
        }
    }
    Err(format!(
        "invalid literal '{rhs}': expected true, false, integer, or double-quoted string"
    ))
}

fn is_integer_literal(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn parse_quoted_string(inner: &str) -> std::result::Result<String, String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    return Err(format!("unsupported escape '\\{other}' in string literal"));
                }
                None => return Err("dangling escape in string literal".to_owned()),
            },
            '"' => return Err("unescaped '\"' inside string literal".to_owned()),
            other => out.push(other),
        }
    }
    Ok(out)
}
