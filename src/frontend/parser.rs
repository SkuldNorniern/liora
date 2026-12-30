use crate::diagnostics::{ErrorCode, Span};
use crate::frontend::Lexer;
use crate::frontend::ast::*;
use crate::frontend::later::LaterKind;
use crate::frontend::token_type::{Token, TokenType};
use crate::runtime::js_str::lone;
use crate::runtime::stack;

mod cover;
pub mod using;
pub(crate) use cover::assignment_binding;

const MAX_RECURSION: u32 = 2_000;
/// The links of one chain, like `1+1+…` or `a.b.c…`, with those of the chains inside it.
const LONGEST_CHAIN: usize = 10_000;

fn is_keyword_token(tt: &TokenType) -> bool {
    matches!(
        tt,
        TokenType::Break
            | TokenType::Case
            | TokenType::Catch
            | TokenType::Class
            | TokenType::Const
            | TokenType::Continue
            | TokenType::Debugger
            | TokenType::Default
            | TokenType::Delete
            | TokenType::Do
            | TokenType::Else
            | TokenType::Export
            | TokenType::Extends
            | TokenType::Finally
            | TokenType::For
            | TokenType::Function
            | TokenType::If
            | TokenType::Import
            | TokenType::In
            | TokenType::Instanceof
            | TokenType::Of
            | TokenType::Let
            | TokenType::New
            | TokenType::Return
            | TokenType::Super
            | TokenType::Switch
            | TokenType::This
            | TokenType::Throw
            | TokenType::Try
            | TokenType::Typeof
            | TokenType::Var
            | TokenType::Void
            | TokenType::While
            | TokenType::With
            | TokenType::Yield
            | TokenType::Async
            | TokenType::Await
            | TokenType::Null
            | TokenType::True
            | TokenType::False
    )
}

/// A high surrogate escape followed by a low surrogate escape is one
/// character. The low escape is consumed when it pairs; otherwise nothing is.
fn combine_surrogate_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, high: u32) -> Option<char> {
    if !(0xD800..=0xDBFF).contains(&high) {
        return None;
    }
    let mut ahead = chars.clone();
    if ahead.next() != Some('\\') || ahead.next() != Some('u') {
        return None;
    }
    let digits: String = ahead.by_ref().take(4).collect();
    if digits.len() != 4 {
        return None;
    }
    let low = u32::from_str_radix(&digits, 16).ok()?;
    if !(0xDC00..=0xDFFF).contains(&low) {
        return None;
    }
    *chars = ahead;
    char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
}

/// The texts of a template literal, as written with line ends made `\n`, and the source of the
/// substitutions between them.
fn split_template(raw: &str) -> (Vec<String>, Vec<String>) {
    let inner = raw.strip_prefix('`').and_then(|s| s.strip_suffix('`')).unwrap_or(raw);
    let (mut texts, mut sources) = (Vec::new(), Vec::new());
    let mut text = String::new();
    let mut at = 0;
    while let Some(ch) = inner[at..].chars().next() {
        at += ch.len_utf8();
        match ch {
            '\\' => {
                text.push(ch);
                if let Some(next) = inner[at..].chars().next().filter(|next| *next != '\r') {
                    text.push(next);
                    at += next.len_utf8();
                }
            }
            '\r' => {
                text.push('\n');
                if inner[at..].starts_with('\n') {
                    at += 1;
                }
            }
            '$' if inner[at..].starts_with('{') => {
                at += 1;
                let length = super::lexer::substitution_len(&inner[at..]);
                sources.push(inner[at..at + length].to_string());
                texts.push(std::mem::take(&mut text));
                at = (at + length + 1).min(inner.len());
            }
            _ => text.push(ch),
        }
    }
    texts.push(text);
    (texts, sources)
}

/// The value of a template's text, or `None` when it has an escape that is not one.
fn cook(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            lone::push_char(&mut out, ch);
            continue;
        }
        match chars.next()? {
            'n' => lone::push_char(&mut out, '\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0C'),
            'v' => out.push('\x0B'),
            '0' if !chars.peek().is_some_and(char::is_ascii_digit) => out.push('\0'),
            '0'..='9' => return None,
            'x' => {
                let (high, low) = (chars.next()?.to_digit(16)?, chars.next()?.to_digit(16)?);
                lone::push_char(&mut out, char::from_u32(high * 16 + low)?);
            }
            'u' if chars.next_if_eq(&'{').is_some() => {
                let mut code = 0u32;
                let mut digits = 0;
                loop {
                    match chars.next()? {
                        '}' if digits > 0 => break,
                        c => code = code.checked_mul(16)?.checked_add(c.to_digit(16)?).filter(|code| *code <= 0x10FFFF)?,
                    }
                    digits += 1;
                }
                match char::from_u32(code) {
                    Some(c) => lone::push_char(&mut out, c),
                    None => lone::push_lone(&mut out, code),
                }
            }
            'u' => {
                let digits: String = chars.by_ref().take(4).collect();
                if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                let code = u32::from_str_radix(&digits, 16).ok()?;
                match char::from_u32(code).or_else(|| combine_surrogate_escape(&mut chars, code)) {
                    Some(c) => out.push(c),
                    None => lone::push_lone(&mut out, code),
                }
            }
            '\n' | '\u{2028}' | '\u{2029}' => {}
            c => lone::push_char(&mut out, c),
        }
    }
    Some(out)
}

/// Whether a string literal's text has a `\uD800`-`\uDFFF` escape that is not half of a pair.
fn has_lone_surrogate_escape(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let unit = |at: usize| -> Option<u32> {
        if bytes.get(at) == Some(&b'\\') && bytes.get(at + 1) == Some(&b'u') {
            u32::from_str_radix(raw.get(at + 2..at + 6)?, 16).ok()
        } else {
            None
        }
    };
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' {
            match unit(at) {
                Some(high @ 0xD800..=0xDBFF) => {
                    if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) {
                        at += 12;
                        continue;
                    }
                    return true;
                }
                Some(0xDC00..=0xDFFF) => return true,
                Some(_) => {
                    at += 6;
                    continue;
                }
                None => {
                    at += 2;
                    continue;
                }
            }
        }
        at += 1;
    }
    false
}

/// Whether a string literal's text has an octal escape other than `\0`, or `\8` or `\9`.
fn has_legacy_octal_escape(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' {
            match bytes.get(at + 1) {
                Some(b'1'..=b'9') => return true,
                Some(b'0') if bytes.get(at + 2).is_some_and(u8::is_ascii_digit) => return true,
                _ => at += 2,
            }
        } else {
            at += 1;
        }
    }
    false
}

fn process_string_escapes(raw: &str) -> String {
    let mut result = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            lone::push_char(&mut result, ch);
            continue;
        }
        match chars.next() {
            None => lone::push_char(&mut result, '\\'),
            Some('n') => result.push('\n'),
            Some('r') => result.push('\r'),
            Some('t') => result.push('\t'),
            Some('b') => result.push('\x08'),
            Some('f') => result.push('\x0C'),
            Some('v') => result.push('\x0B'),
            Some(first @ '0'..='7') => {
                let mut value = first.to_digit(8).unwrap_or(0);
                let more = if first <= '3' { 2 } else { 1 };
                for _ in 0..more {
                    match chars.next_if(|c| ('0'..='7').contains(c)) {
                        Some(digit) => value = value * 8 + digit.to_digit(8).unwrap_or(0),
                        None => break,
                    }
                }
                lone::push_char(&mut result, char::from_u32(value).unwrap_or('\0'));
            }
            Some('x') => {
                let h1 = chars.next();
                let h2 = chars.next();
                if let (Some(a), Some(b)) = (
                    h1.and_then(|c| c.to_digit(16)),
                    h2.and_then(|c| c.to_digit(16)),
                ) {
                    let code_point = (a << 4) | b;
                    // SAFETY: code_point is <= 0xFF so always valid
                    lone::push_char(&mut result, char::from_u32(code_point).unwrap());
                } else {
                    lone::push_char(&mut result, 'x');
                    if let Some(a) = h1 {
                        lone::push_char(&mut result, a);
                    }
                    if let Some(b) = h2 {
                        lone::push_char(&mut result, b);
                    }
                }
            }
            Some('u') => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    let mut hex = String::new();
                    for c in chars.by_ref() {
                        if c == '}' {
                            break;
                        }
                        hex.push(c);
                    }
                    if let Ok(code_point) = u32::from_str_radix(&hex, 16) {
                        if let Some(c) = char::from_u32(code_point) {
                            lone::push_char(&mut result, c);
                        } else if code_point <= 0xDFFF {
                            lone::push_lone(&mut result, code_point);
                        } else {
                            result.push_str("\\u{");
                            result.push_str(&hex);
                            lone::push_char(&mut result, '}');
                        }
                    } else {
                        result.push_str("\\u{");
                        result.push_str(&hex);
                        lone::push_char(&mut result, '}');
                    }
                } else {
                    let digits: String = chars.by_ref().take(4).collect();
                    if digits.len() == 4 {
                        if let Ok(code_point) = u32::from_str_radix(&digits, 16) {
                            if let Some(c) = char::from_u32(code_point) {
                                lone::push_char(&mut result, c);
                            } else if let Some(c) = combine_surrogate_escape(&mut chars, code_point) {
                                lone::push_char(&mut result, c);
                            } else {
                                lone::push_lone(&mut result, code_point);
                            }
                        } else {
                            result.push_str("\\u");
                            result.push_str(&digits);
                        }
                    } else {
                        result.push_str("\\u");
                        result.push_str(&digits);
                    }
                }
            }
            Some('\n' | '\u{2028}' | '\u{2029}') => {}
            Some('\r') => {
                chars.next_if_eq(&'\n');
            }
            Some(c) => lone::push_char(&mut result, c),
        }
    }
    result
}

#[derive(Debug)]
pub struct ParseError {
    pub code: ErrorCode,
    pub message: String,
    pub span: Option<Span>,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let loc = self.span.map(|s| format!(" at {}", s)).unwrap_or_default();
        write!(f, "{} ({}){}", self.message, self.code, loc)
    }
}

impl std::error::Error for ParseError {}

fn binary_op_precedence(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Comma => 0,
        BinaryOp::Pow => 14,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => 12,
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Concat => 11,
        BinaryOp::LeftShift | BinaryOp::RightShift | BinaryOp::UnsignedRightShift => 10,
        BinaryOp::Lt
        | BinaryOp::Lte
        | BinaryOp::Gt
        | BinaryOp::Gte
        | BinaryOp::Instanceof
        | BinaryOp::In => 9,
        BinaryOp::Eq | BinaryOp::NotEq | BinaryOp::StrictEq | BinaryOp::StrictNotEq => 8,
        BinaryOp::BitwiseAnd => 7,
        BinaryOp::BitwiseXor => 6,
        BinaryOp::BitwiseOr => 5,
        BinaryOp::LogicalAnd => 4,
        BinaryOp::LogicalOr => 3,
        BinaryOp::NullishCoalescing => 2,
    }
}

/// What the target of a compound assignment holds, as an operand of its operator.
pub(crate) fn held_by(target: &Expression, id: NodeId) -> Expression {
    match target {
        Expression::Member(member) if !matches!(member.object.as_ref(), Expression::Super(_)) => Expression::Target(TargetExpr { id, span: member.span }),
        other => other.clone(),
    }
}

/// Starts the engine's own scripts, whose RegExp literals do not show in the legacy properties.
pub const SELF_HOSTED_MARK: &str = "// liora:self-hosted\n";

pub struct Parser {
    source: std::rc::Rc<str>,
    self_hosted: bool,
    /// What is known of the functions of a script of the engine without reading them.
    outline: Option<super::outline::Outline>,
    /// Where the text being read ends.
    end: u32,
    /// The node ids the last function body took, and whether it has arrow functions.
    body_cost: (u32, bool),
    tokens: super::token_list::TokenList,
    pos: usize,
    next_id: u32,
    recursion_depth: u32,
    /// The most links on a way down the expression being read: its chains are read in a loop,
    /// but what walks the tree calls itself for each link.
    links: usize,
    /// Nesting depth of generator function bodies. Yield is only a keyword when > 0.
    generator_depth: u32,
    async_depth: u32,
    /// One in a module, where `await` is reserved in every function.
    module_floor: u32,
    /// Inside a class static block, outside any function of its own.
    static_block: bool,
    /// The next statement is the body of an `if`, loop, `with` or label.
    substatement: bool,
    /// The function read next was read before, as a declaration: its name needs no second look.
    reread: bool,
    /// Set while reading a `for (...)` head's first expression, where `in`
    /// starts a for-in loop instead of being an operator.
    no_in: bool,
    /// For each `(` token, the index of its matching `)`; built on demand and
    /// dropped when tokens are re-scanned.
    paren_matches: Option<Vec<u32>>,
    /// Arrow functions parsed so far; a function body that moved it contains one.
    arrow_count: u32,
    eval_calls: u32,
    /// The direct evals the parameters of the arrow function about to be read held.
    param_evals: u32,
    /// While above zero, passed tokens may be read again and are kept.
    token_pins: u32,
    /// How many functions are around what is being read.
    function_depth: u32,
    /// Functions deeper than this lose their bodies (see `later`).
    later_from: u32,
    export_attributes: Vec<(String, Vec<(String, String)>)>,
    marks: cover::Marks,
    /// The first `{ a = 1 }` in what is being read, which only a pattern may contain.
    cover_init: Option<Span>,
    /// The expression about to be read may be a pattern: its literals keep their shorthand initializers.
    cover_ok: bool,
    /// The classes being read, innermost last: an id and the private names that class declares.
    private_scopes: Vec<(u64, Vec<String>)>,
    using: using::Using,
}

/// Numbers classes with private names over all scripts: one object can hold `#x` of several.
static CLASSES_READ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Shorter function bodies are kept: what stands for them would not be smaller.
const LATER_MIN: u32 = 60;

/// `LIORA_LATER` sets another length; 0 keeps every body.
fn later_min() -> u32 {
    static LEAST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LEAST.get_or_init(|| match std::env::var("LIORA_LATER").ok().and_then(|value| value.parse().ok()) {
        Some(0) => u32::MAX,
        Some(least) => least,
        None => LATER_MIN,
    })
}

impl Parser {
    pub fn new(source: &str) -> Self {
        Self::over(std::rc::Rc::from(source), crate::diagnostics::Position::start(), u32::MAX, false, false)
    }

    /// A parser for module code, which has no HTML-like comments.
    pub fn new_module(source: &str) -> Self {
        Self::over(std::rc::Rc::from(source), crate::diagnostics::Position::start(), u32::MAX, true, false)
    }

    /// A parser that has the bodies of functions inside more than `depth` others read again when
    /// they are called.
    pub fn new_later(source: &str, depth: u32) -> Self {
        Self::over(std::rc::Rc::from(source), crate::diagnostics::Position::start(), u32::MAX, false, true).later_from(depth)
    }

    fn later_from(mut self, depth: u32) -> Self {
        self.later_from = depth;
        self
    }

    /// Reads the text between two places of `source`.
    fn over(source: std::rc::Rc<str>, start: crate::diagnostics::Position, end: u32, module: bool, later: bool) -> Self {
        let mut lexer = Lexer::from_shared(std::rc::Rc::clone(&source)).starting_at(start);
        if module {
            lexer = lexer.in_module();
        }
        let head = &source.as_bytes()[..source.len().min(128)];
        let mark = head.windows(SELF_HOSTED_MARK.len()).position(|window| window == SELF_HOSTED_MARK.as_bytes());
        let self_hosted = mark.is_some();
        let outline = mark.filter(|_| later && later_min() == LATER_MIN).and_then(|at| super::outline::Outline::of(&source, at));
        let mut tokens = super::token_list::TokenList::default();
        while let Some(mut token) = lexer.next_in_stream() {
            if token.span.start.byte_offset >= end {
                break;
            }
            // `of` is an identifier except at the separator in a for-of head.
            if token.token_type == TokenType::Of { token.token_type = TokenType::Identifier; }
            let place = token.span.start;
            let opens = token.token_type == TokenType::LeftBrace;
            tokens.push(token);
            if opens && let Some(body) = outline.as_ref().and_then(|outline| outline.body(place, end)) {
                lexer = lexer.starting_at(body.closing(place));
            }
        }
        Self {
            source,
            self_hosted,
            outline,
            end,
            body_cost: (0, false),
            tokens,
            pos: 0,
            next_id: 0,
            recursion_depth: 0,
            links: 0,
            generator_depth: 0,
            async_depth: 0,
            module_floor: 0,
            static_block: false,
            substatement: false,
            reread: false,
            no_in: false,
            paren_matches: None,
            arrow_count: 0,
            eval_calls: 0,
            param_evals: 0,
            token_pins: 0,
            function_depth: 0,
            later_from: u32::MAX,
            export_attributes: Vec::new(),
            marks: cover::Marks::default(),
            cover_init: None,
            cover_ok: false,
            private_scopes: Vec::new(),
            using: using::Using::default(),
        }
    }

    /// Reads a function whose body was dropped; those inside it lose theirs again.
    pub(crate) fn again(source: std::rc::Rc<str>, text: &super::later::LaterText) -> Result<FunctionExprData, ParseError> {
        let mut parser = Self::over(source, text.at, text.end, false, true).later_from(1);
        parser.next_id = text.id;
        parser.generator_depth = u32::from(text.in_generator);
        parser.async_depth = u32::from(text.in_async);
        parser.module_floor = u32::from(text.in_module);
        if text.kind == LaterKind::Expression {
            parser.reread = true;
            return match parser.parse_expression_no_comma()? {
                Expression::FunctionExpr(function) => Ok(function),
                Expression::ArrowFunction(arrow) => Ok(FunctionExprData {
                    class_ctor: false,
                    id: arrow.id,
                    span: arrow.span,
                    name: None,
                    params: arrow.params,
                    body: arrow.body.into_block(arrow.span),
                    is_generator: false,
                    is_async: arrow.is_async,
                    inferred_name: true,
                    contains_arrow: false,
                    has_eval: arrow.has_eval,
                    is_arrow: true,
                    is_method: false,
                    source: arrow.source,
                }),
                other => Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "expected a function".to_string(), span: Some(other.span()) }),
            };
        }
        let id = parser.next_id();
        let start = parser.expect_span(TokenType::LeftParen)?;
        let (params, _) = parser.parse_function_params(text.is_generator, text.is_async)?;
        parser.enter_function(text.is_generator, text.is_async);
        let body = parser.function_body()?;
        let body = if text.kind == LaterKind::ClassMethod { parser.class_code_block(body) } else { body };
        Ok(FunctionExprData {
            class_ctor: false,
            id,
            span: start.merge(body.span()),
            name: None,
            params,
            body: std::rc::Rc::new(body),
            is_generator: text.is_generator,
            is_async: text.is_async,
            inferred_name: true,
            contains_arrow: parser.arrow_count > 0,
            has_eval: parser.eval_calls > 0,
            is_arrow: false,
            is_method: true,
            source: Some(std::rc::Rc::clone(&parser.source)),
        })
    }

    fn function_body(&mut self) -> Result<Statement, ParseError> {
        if let Some(place) = self.current().filter(|token| token.token_type == TokenType::LeftBrace).map(|token| token.span.start)
            && let Some(body) = self.outline.as_ref().and_then(|outline| outline.body(place, self.end))
        {
            self.expect(TokenType::LeftBrace)?;
            self.expect(TokenType::RightBrace)?;
            self.next_id += body.ids;
            self.arrow_count += u32::from(body.has_arrow);
            return Ok(Statement::Later(Box::new(body.later(place))));
        }
        let (ids, arrows) = (self.next_id, self.arrow_count);
        self.function_depth += 1;
        let body = self.parse_block();
        self.function_depth -= 1;
        self.body_cost = (self.next_id - ids, self.arrow_count != arrows);
        body
    }

    /// Whether the function whose first token is at `at` stands in parentheses of its own or
    /// after `!`: it is most likely called at once.
    fn called_at_once(&self, at: usize) -> bool {
        let before = |back: usize| at.checked_sub(back).and_then(|at| self.tokens.get(at)).map(|token| &token.token_type);
        match before(1) {
            Some(TokenType::LogicalNot) => true,
            Some(TokenType::LeftParen) => !matches!(before(2), Some(TokenType::Identifier | TokenType::RightParen | TokenType::RightBracket | TokenType::RightBrace)),
            _ => false,
        }
    }

    /// The body to keep of a function just read, whose text starts at `at`.
    fn settle_body(
        &self,
        body: Statement,
        name: Option<&str>,
        params: &[Param],
        (at, kind, id): (crate::diagnostics::Position, LaterKind, NodeId),
        (is_generator, is_async, is_arrow): (bool, bool, bool),
    ) -> std::rc::Rc<Statement> {
        let span = body.span();
        let read = !matches!(body, Statement::Later(_));
        if read && (self.function_depth < self.later_from || span.end.byte_offset - span.start.byte_offset < later_min()) {
            return std::rc::Rc::new(body);
        }
        let text = super::later::LaterText {
            at,
            end: span.end.byte_offset,
            kind,
            is_generator,
            is_async,
            in_generator: self.generator_depth > 0,
            in_async: self.async_depth > 0,
            in_module: self.module_floor > 0,
            id: id.0,
        };
        let body = match body {
            Statement::Later(body) => Statement::Later(Box::new(super::later::LaterBody { text, ..*body })),
            body => super::later::drop_body(name, params, body, is_arrow, text),
        };
        #[cfg(test)]
        if read && let Statement::Later(body) = &body {
            super::outline::tests::note(body, self.body_cost);
        }
        std::rc::Rc::new(body)
    }

    /// Whether the `(` at token `open` closes with a `)` followed by `=>`:
    /// only then can it start arrow parameters. Checking first keeps deeply
    /// nested parentheses linear instead of re-parsing each level twice.
    fn parens_precede_arrow(&mut self, open: usize) -> bool {
        if self.paren_matches.is_none() {
            let mut matches = vec![u32::MAX; self.tokens.len()];
            let mut stack = Vec::new();
            for (i, token) in self.tokens.iter() {
                match token.token_type {
                    TokenType::LeftParen => stack.push(i),
                    TokenType::RightParen => {
                        if let Some(start) = stack.pop() {
                            matches[start] = i as u32;
                        }
                    }
                    _ => {}
                }
            }
            self.paren_matches = Some(matches);
        }
        let close = self.paren_matches.as_ref().and_then(|m| m.get(open)).copied().unwrap_or(u32::MAX);
        // Unknown (unbalanced) parentheses: let the parser try.
        close == u32::MAX
            || matches!(self.tokens.get(close as usize + 1).map(|t| &t.token_type), Some(TokenType::Arrow))
    }

    fn advance(&mut self) {
        if self.pos < self.tokens.len() {
            self.pos += 1;
            if self.pos.is_multiple_of(4096) && self.token_pins == 0 {
                self.tokens.release_before(self.pos - 1);
            }
        }
    }

    fn advance_take(&mut self) -> Token {
        let tok = self.tokens[self.pos].clone();
        self.advance();
        tok
    }

    /// Ends a statement: a `;`, or automatic semicolon insertion before a
    /// `}`, the end of input, or a token on a later line. Anything else on
    /// the same line is a syntax error (`a b c`).
    fn end_statement(&mut self) -> Result<(), ParseError> {
        if self.optional(TokenType::Semicolon) {
            return Ok(());
        }
        let Some(next) = self.current() else { return Ok(()) };
        if matches!(next.token_type, TokenType::RightBrace | TokenType::Eof) {
            return Ok(());
        }
        if self.line_break_before(self.pos) {
            return Ok(());
        }
        Err(ParseError {
            code: ErrorCode::ParseUnexpectedToken,
            message: format!("unexpected token '{}': expected ';' or a line break", next.lexeme),
            span: Some(next.span),
        })
    }

    /// Whether a line terminator, in a comment or not, lies between token `at` and the one before it.
    fn line_break_before(&self, at: usize) -> bool {
        let (Some(previous), Some(token)) = (at.checked_sub(1).and_then(|i| self.tokens.get(i)), self.tokens.get(at)) else { return false };
        let gap = self.source.as_bytes().get(previous.span.end.byte_offset as usize..token.span.start.byte_offset as usize).unwrap_or_default();
        gap.iter().enumerate().any(|(i, byte)| matches!(byte, b'\n' | b'\r') || (*byte == 0xE2 && gap.get(i + 1) == Some(&0x80) && matches!(gap.get(i + 2), Some(0xA8 | 0xA9))))
    }

    fn peek(&self) -> Option<&TokenType> {
        self.tokens.get(self.pos + 1).map(|t| &t.token_type)
    }

    fn current(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_expression_no_comma(&mut self) -> Result<Expression, ParseError> {
        self.parse_expression_prec(2)
    }

    fn next_id(&mut self) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        id
    }

    fn check_recursion(&mut self) -> Result<(), ParseError> {
        if self.recursion_depth >= MAX_RECURSION || stack::is_low() {
            return Err(ParseError {
                code: ErrorCode::ParseRecursionLimit,
                message: "parser recursion limit exceeded".to_string(),
                span: self.current().map(|t| t.span),
            });
        }
        self.recursion_depth += 1;
        Ok(())
    }

    fn link(&mut self) -> Result<(), ParseError> {
        self.links += 1;
        if self.links > LONGEST_CHAIN.min(stack::size() / if cfg!(debug_assertions) { 4096 } else { 1024 }) {
            return Err(ParseError {
                code: ErrorCode::ParseRecursionLimit,
                message: "expression is too long".to_string(),
                span: self.current().map(|t| t.span),
            });
        }
        Ok(())
    }

    fn end_recursion(&mut self) {
        self.recursion_depth = self.recursion_depth.saturating_sub(1);
    }

    /// `expect` for callers that need only the token's span: no lexeme copy.
    fn expect_span(&mut self, tt: TokenType) -> Result<Span, ParseError> {
        let Some(token) = self.current() else {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedEofExpected,
                message: format!("unexpected end of input, expected {:?}", tt),
                span: None,
            });
        };
        let span = token.span;
        let contextual_of = tt == TokenType::Of && token.token_type == TokenType::Identifier && token.lexeme == "of";
        if !contextual_of && std::mem::discriminant(&token.token_type) != std::mem::discriminant(&tt) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: format!("unexpected token {:?}, expected {:?}", token.token_type, tt),
                span: Some(span),
            });
        }
        self.advance();
        Ok(span)
    }

    fn expect(&mut self, tt: TokenType) -> Result<Token, ParseError> {
        let token = self
            .current()
            .ok_or_else(|| ParseError {
                code: ErrorCode::ParseUnexpectedEofExpected,
                message: format!("unexpected end of input, expected {:?}", tt),
                span: None,
            })?
            .clone();

        let contextual_of = tt == TokenType::Of && token.token_type == TokenType::Identifier && token.lexeme == "of";
        if !contextual_of && std::mem::discriminant(&token.token_type) != std::mem::discriminant(&tt) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: format!("unexpected token {:?}, expected {:?}", token.token_type, tt),
                span: Some(token.span),
            });
        }
        self.advance();
        Ok(token)
    }

    /// Consume an identifier or keyword token as a property name.
    /// In JS, all keywords are valid property names after `.` or in object literals.
    fn expect_property_name(&mut self) -> Result<Token, ParseError> {
        let token = self
            .current()
            .ok_or_else(|| ParseError {
                code: ErrorCode::ParseUnexpectedEofExpected,
                message: "unexpected end of input, expected property name".to_string(),
                span: None,
            })?
            .clone();

        if token.token_type == TokenType::Identifier || token.token_type.is_keyword() {
            self.advance();
            Ok(token)
        } else {
            Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: format!(
                    "unexpected token {:?}, expected Identifier",
                    token.token_type
                ),
                span: Some(token.span),
            })
        }
    }

    /// Consume a binding identifier: Identifier or Yield (yield is a valid identifier in binding positions).
    /// Returns (name, span).
    /// An identifier token spelled with an escape whose text is a reserved word.
    fn escaped_reserved_word(&self, token: &Token) -> bool {
        const RESERVED: &[&str] = &[
            "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "enum", "export", "extends", "false",
            "finally", "for", "function", "if", "import", "in", "instanceof", "new", "null", "return", "super", "switch", "this", "throw", "true", "try",
            "typeof", "var", "void", "while", "with",
        ];
        token.token_type == TokenType::Identifier
            && RESERVED.contains(&token.lexeme.as_str())
            && self.token_is_escaped(token)
    }

    fn reserved_word_error(&self, token: &Token) -> ParseError {
        ParseError {
            code: ErrorCode::ParseUnexpectedToken,
            message: format!("'{}' is a reserved word and cannot be written with an escape", token.lexeme),
            span: Some(token.span),
        }
    }

    fn expect_binding_identifier(&mut self) -> Result<(String, Span), ParseError> {
        let token = self
            .current()
            .ok_or_else(|| ParseError {
                code: ErrorCode::ParseUnexpectedEofExpected,
                message: "unexpected end of input, expected identifier".to_string(),
                span: None,
            })?
            .clone();
        if self.escaped_reserved_word(&token) {
            return Err(self.reserved_word_error(&token));
        }
        let name = match &token.token_type {
            TokenType::Identifier => token.lexeme.to_string(),
            TokenType::Yield => "yield".to_string(),
            TokenType::Async => "async".to_string(),
            TokenType::Await => "await".to_string(),
            TokenType::Let => "let".to_string(),
            _ => {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: format!(
                        "unexpected token {:?}, expected Identifier",
                        token.token_type
                    ),
                    span: Some(token.span),
                });
            }
        };
        if (name == "await" && (self.async_depth > 0 || self.static_block && !self.using.arrow_awaits)) || (name == "arguments" && self.static_block) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: format!("'{name}' is reserved here"),
                span: Some(token.span),
            });
        }
        if name == "yield" && self.generator_depth > 0 {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "yield is reserved in generator functions".to_string(),
                span: Some(token.span),
            });
        }
        let span = token.span;
        self.advance();
        Ok((name, span))
    }

    fn has_await_token_between(&self, start_index: usize, end_index_exclusive: usize) -> bool {
        // `await` as a property name (`{ await: x }`, `o.await`) is fine.
        // So is one inside a function a default value makes.
        let end = end_index_exclusive.min(self.tokens.len());
        let is = |at: usize, token_type: TokenType| self.tokens.get(at).is_some_and(|token| token.token_type == token_type);
        let mut index = start_index;
        while index < end {
            if is(index, TokenType::LeftBrace) && index > start_index && (is(index - 1, TokenType::Arrow) || is(index - 1, TokenType::RightParen)) {
                index = self.matching_close(index, end);
            } else if is(index, TokenType::Arrow) && !is(index + 1, TokenType::LeftBrace) && self.arrow_is_async(index, start_index) {
                index += 1;
                while index < end && !is(index, TokenType::Comma) && !is(index, TokenType::RightParen) {
                    index = self.matching_close(index, end) + 1;
                }
                continue;
            } else if is(index, TokenType::Await)
                && !(index + 1 < end && is(index + 1, TokenType::Colon))
                && !(index > start_index && is(index - 1, TokenType::Dot))
            {
                return true;
            }
            index += 1;
        }
        false
    }

    /// The index of the bracket closing the one at `open`; `open` itself for any other token.
    fn matching_close(&self, open: usize, end: usize) -> usize {
        let mut depth = 0usize;
        for index in open..end {
            match self.tokens.get(index).map(|token| &token.token_type) {
                Some(TokenType::LeftBrace | TokenType::LeftParen | TokenType::LeftBracket) => depth += 1,
                Some(TokenType::RightBrace | TokenType::RightParen | TokenType::RightBracket) => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 0 {
                return index;
            }
        }
        end
    }

    /// Whether the arrow at `arrow` follows `async x` or `async (…)`.
    fn arrow_is_async(&self, arrow: usize, start: usize) -> bool {
        let mut at = arrow;
        let mut depth = 0usize;
        while at > start {
            at -= 1;
            match self.tokens.get(at).map(|token| &token.token_type) {
                Some(TokenType::RightParen) => depth += 1,
                Some(TokenType::LeftParen) => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 0 {
                break;
            }
        }
        at > start && self.tokens.get(at - 1).is_some_and(|token| token.token_type == TokenType::Async)
    }

    fn has_super_token_between(&self, start_index: usize, end_index_exclusive: usize) -> bool {
        self.has_token_between(start_index, end_index_exclusive, TokenType::Super)
    }

    fn has_token_between(
        &self,
        start_index: usize,
        end_index_exclusive: usize,
        token_type: TokenType,
    ) -> bool {
        if start_index >= end_index_exclusive || end_index_exclusive > self.tokens.len() {
            return false;
        }
        let target = std::mem::discriminant(&token_type);
        self.tokens
            .range(start_index, end_index_exclusive)
            .any(|token| std::mem::discriminant(&token.token_type) == target)
    }

    fn optional(&mut self, tt: TokenType) -> bool {
        if self
            .current()
            .map(|t| std::mem::discriminant(&t.token_type) == std::mem::discriminant(&tt))
            .unwrap_or(false)
        {
            self.advance();
            true
        } else {
            false
        }
    }

    fn skip_until_class_body_brace(&mut self) -> Result<(), ParseError> {
        let mut depth: i32 = 0;
        loop {
            let tt = self
                .current()
                .ok_or_else(|| ParseError {
                    code: ErrorCode::ParseUnexpectedEofExpected,
                    message: "unexpected end while skipping to class body".to_string(),
                    span: None,
                })?
                .token_type
                .clone();
            if matches!(tt, TokenType::LeftBrace) && depth == 0 {
                self.advance();
                break;
            }
            match &tt {
                TokenType::LeftParen | TokenType::LeftBracket | TokenType::LeftBrace => depth += 1,
                TokenType::RightParen | TokenType::RightBracket | TokenType::RightBrace => {
                    depth -= 1
                }
                _ => {}
            }
            self.advance();
        }
        Ok(())
    }

    fn skip_balanced_braces(&mut self) -> Result<Span, ParseError> {
        let mut depth: i32 = 1;
        let mut end_span = Span::point(crate::diagnostics::Position::start());
        while depth > 0 {
            let token = self
                .current()
                .ok_or_else(|| ParseError {
                    code: ErrorCode::ParseUnexpectedEofExpected,
                    message: "unexpected end while skipping class body".to_string(),
                    span: None,
                })?
                .clone();
            match &token.token_type {
                TokenType::LeftBrace => depth += 1,
                TokenType::RightBrace => {
                    depth -= 1;
                    if depth == 0 {
                        end_span = token.span;
                    }
                }
                _ => {}
            }
            self.advance();
        }
        Ok(end_span)
    }

    pub fn parse(&mut self) -> Result<Script, ParseError> {
        let start_span = self
            .current()
            .map(|t| t.span)
            .unwrap_or(Span::point(crate::diagnostics::Position::start()));
        let id = self.next_id();

        let mut body = Vec::new();
        while !matches!(self.current().map(|t| &t.token_type), Some(TokenType::Eof) | None) {
            self.using.forbidden = true;
            body.push(self.parse_statement()?);
        }

        let end_span = self.current().map(|t| t.span).unwrap_or(start_span);
        let span = start_span.merge(end_span);

        Ok(Script { id, span, body })
    }

    /// The source text this parser reads; its functions' spans index it.
    pub fn source_text(&self) -> std::rc::Rc<str> {
        std::rc::Rc::clone(&self.source)
    }

    /// Parses an ES module: strict code where `await` is reserved and
    /// top-level `await` is allowed, with import and export declarations.
    pub fn parse_module(&mut self) -> Result<Module, ParseError> {
        let start_span = self.current().map(|t| t.span).unwrap_or(Span::point(crate::diagnostics::Position::start()));
        self.async_depth += 1;
        self.module_floor = 1;
        let mut items = Vec::new();
        while !matches!(self.current().map(|t| &t.token_type), Some(TokenType::Eof) | None) {
            let token_type = self.current().map(|t| t.token_type.clone());
            let item = match token_type {
                // `import(` and `import.meta` are expressions.
                Some(TokenType::Import) if !matches!(self.peek(), Some(TokenType::LeftParen) | Some(TokenType::Dot)) => {
                    ModuleItem::Import(self.parse_import_declaration()?)
                }
                Some(TokenType::Export) => ModuleItem::Export(self.parse_export_declaration()?),
                _ => ModuleItem::Statement(self.parse_statement()?),
            };
            items.push(item);
        }
        self.async_depth -= 1;
        let end_span = self.current().map(|t| t.span).unwrap_or(start_span);
        let using = self.module_using();
        Ok(Module { span: start_span.merge(end_span), items, using, export_attributes: std::mem::take(&mut self.export_attributes) })
    }

    fn is_contextual(&self, word: &str) -> bool {
        self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == word && !self.token_is_escaped(t))
    }

    /// A `#` and the name directly after it.
    fn expect_private_name(&mut self) -> Result<Token, ParseError> {
        let hash = self.expect_span(TokenType::Hash)?;
        let name = self.expect_property_name()?;
        if name.span.start.byte_offset != hash.end.byte_offset || name.token_type != TokenType::Identifier && !name.token_type.is_keyword() {
            return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "a private name has no space after '#'".to_string(), span: Some(name.span) });
        }
        Ok(name)
    }

    /// A contextual keyword that is spelled out, which only then is a modifier.
    fn is_modifier(&self, token: &Token, word: &str) -> bool {
        token.token_type == TokenType::Identifier && token.lexeme == word && !self.token_is_escaped(token)
    }

    fn token_is_escaped(&self, token: &Token) -> bool {
        self.source
            .get(token.span.start.byte_offset as usize..token.span.end.byte_offset as usize)
            .is_some_and(|text| text.contains('\\'))
    }

    fn expect_contextual(&mut self, word: &str) -> Result<(), ParseError> {
        if self.is_contextual(word) {
            self.advance();
            return Ok(());
        }
        Err(ParseError {
            code: ErrorCode::ParseUnexpectedToken,
            message: format!("expected '{word}'"),
            span: self.current().map(|t| t.span),
        })
    }

    fn parse_module_specifier(&mut self) -> Result<String, ParseError> {
        let token = self.expect(TokenType::String)?;
        let s = token.lexeme.as_str();
        let raw = s
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(s);
        Ok(process_string_escapes(raw))
    }

    /// An exported or imported name: an identifier, a keyword or a string.
    fn parse_module_export_name(&mut self) -> Result<String, ParseError> {
        if matches!(self.current().map(|t| &t.token_type), Some(TokenType::String)) {
            if let Some(token) = self.current().filter(|t| has_lone_surrogate_escape(&t.lexeme)) {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: "a module export name must be well-formed Unicode".to_string(),
                    span: Some(token.span),
                });
            }
            return self.parse_module_specifier();
        }
        Ok(self.expect_property_name()?.lexeme.to_string())
    }

    /// `with { type: "json" }` after a module specifier.
    fn parse_import_attributes(&mut self) -> Result<Vec<(String, String)>, ParseError> {
        let mut attributes: Vec<(String, String)> = Vec::new();
        if !self.optional(TokenType::With) {
            return Ok(attributes);
        }
        self.expect(TokenType::LeftBrace)?;
        while !self.optional(TokenType::RightBrace) {
            let key = self.parse_module_export_name_or_keyword()?;
            if attributes.iter().any(|(existing, _)| *existing == key) {
                return Err(ParseError {
                    code: ErrorCode::EarlyDuplicateLexical,
                    message: format!("duplicate import attribute '{key}'"),
                    span: self.current().map(|t| t.span),
                });
            }
            self.expect(TokenType::Colon)?;
            let value = self.parse_module_specifier()?;
            attributes.push((key, value));
            if !self.optional(TokenType::Comma) {
                self.expect(TokenType::RightBrace)?;
                break;
            }
        }
        Ok(attributes)
    }

    fn parse_module_export_name_or_keyword(&mut self) -> Result<String, ParseError> {
        self.parse_module_export_name()
    }

    fn parse_export_attributes(&mut self, specifier: &str) -> Result<(), ParseError> {
        let attributes = self.parse_import_attributes()?;
        self.export_attributes.push((specifier.to_string(), attributes));
        Ok(())
    }

    fn parse_import_declaration(&mut self) -> Result<ImportDecl, ParseError> {
        let start = self.expect_span(TokenType::Import)?;
        let mut decl = ImportDecl { span: start, specifier: String::new(), default: None, namespace: None, named: Vec::new(), attributes: Vec::new(), phase: ImportPhase::Evaluation };
        if matches!(self.current().map(|t| &t.token_type), Some(TokenType::String)) {
            decl.specifier = self.parse_module_specifier()?;
        } else {
            let lexeme_at = |p: &Self, offset: usize| p.tokens.get(p.pos + offset).map(|t| (t.token_type.clone(), t.lexeme.to_string()));
            if self.is_contextual("defer") && self.peek() == Some(&TokenType::Multiply) {
                self.advance();
                decl.phase = ImportPhase::Defer;
            } else if self.is_contextual("source")
                && matches!(lexeme_at(self, 1), Some((TokenType::Identifier, ref name)) if name != "from" || matches!(lexeme_at(self, 2), Some((TokenType::Identifier, ref next)) if next == "from"))
            {
                self.advance();
                decl.phase = ImportPhase::Source;
            }
            if !matches!(self.current().map(|t| &t.token_type), Some(TokenType::LeftBrace) | Some(TokenType::Multiply)) {
                decl.default = Some(self.expect_binding_identifier()?.0);
                if decl.phase != ImportPhase::Evaluation || !self.optional(TokenType::Comma) {
                    self.expect_contextual("from")?;
                    decl.specifier = self.parse_module_specifier()?;
                    decl.attributes = self.parse_import_attributes()?;
                    self.end_statement()?;
                    return Ok(decl);
                }
            }
            if self.optional(TokenType::Multiply) {
                self.expect_contextual("as")?;
                decl.namespace = Some(self.expect_binding_identifier()?.0);
            } else {
                self.expect(TokenType::LeftBrace)?;
                while !self.optional(TokenType::RightBrace) {
                    let imported_string = matches!(self.current().map(|t| &t.token_type), Some(TokenType::String));
                    let imported = self.parse_module_export_name()?;
                    let local = if self.is_contextual("as") {
                        self.advance();
                        self.expect_binding_identifier()?.0
                    } else if imported_string {
                        return Err(ParseError {
                            code: ErrorCode::ParseUnexpectedToken,
                            message: "an imported string name needs 'as'".to_string(),
                            span: self.current().map(|t| t.span),
                        });
                    } else {
                        imported.clone()
                    };
                    decl.named.push((imported, local));
                    if !self.optional(TokenType::Comma) {
                        self.expect(TokenType::RightBrace)?;
                        break;
                    }
                }
            }
            self.expect_contextual("from")?;
            decl.specifier = self.parse_module_specifier()?;
        }
        decl.attributes = self.parse_import_attributes()?;
        self.end_statement()?;
        Ok(decl)
    }

    fn parse_export_declaration(&mut self) -> Result<ExportDecl, ParseError> {
        self.expect(TokenType::Export)?;
        let token_type = self.current().map(|t| t.token_type.clone());
        match token_type {
            Some(TokenType::Multiply) => {
                self.advance();
                let alias = if self.is_contextual("as") {
                    self.advance();
                    Some(self.parse_module_export_name()?)
                } else {
                    None
                };
                self.expect_contextual("from")?;
                let from = self.parse_module_specifier()?;
                self.parse_export_attributes(&from)?;
                self.end_statement()?;
                Ok(ExportDecl::All { from, alias })
            }
            Some(TokenType::LeftBrace) => {
                self.advance();
                let mut specifiers = Vec::new();
                let mut string_local = None;
                while !self.optional(TokenType::RightBrace) {
                    if string_local.is_none() && matches!(self.current().map(|t| &t.token_type), Some(TokenType::String)) {
                        string_local = self.current().map(|t| t.span);
                    }
                    let local = self.parse_module_export_name()?;
                    let exported = if self.is_contextual("as") {
                        self.advance();
                        self.parse_module_export_name()?
                    } else {
                        local.clone()
                    };
                    specifiers.push((local, exported));
                    if !self.optional(TokenType::Comma) {
                        self.expect(TokenType::RightBrace)?;
                        break;
                    }
                }
                let from = if self.is_contextual("from") {
                    self.advance();
                    let from = self.parse_module_specifier()?;
                    self.parse_export_attributes(&from)?;
                    Some(from)
                } else {
                    None
                };
                if let (None, Some(span)) = (&from, string_local) {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "a string name can only be exported from another module".to_string(),
                        span: Some(span),
                    });
                }
                self.end_statement()?;
                Ok(ExportDecl::Named { specifiers, from })
            }
            Some(TokenType::Default) => {
                self.advance();
                let named_follows = |p: &Self, offset: usize| {
                    p.tokens.get(p.pos + offset).is_some_and(|t| t.token_type == TokenType::Identifier)
                };
                match self.current().map(|t| t.token_type.clone()) {
                    Some(TokenType::Function) if named_follows(self, 1) || (self.peek() == Some(&TokenType::Multiply) && named_follows(self, 2)) => {
                        Ok(ExportDecl::DefaultDeclaration(self.parse_statement()?))
                    }
                    Some(TokenType::Async)
                        if self.peek() == Some(&TokenType::Function)
                            && (named_follows(self, 2) || (self.tokens.get(self.pos + 2).is_some_and(|t| t.token_type == TokenType::Multiply) && named_follows(self, 3))) =>
                    {
                        Ok(ExportDecl::DefaultDeclaration(self.parse_statement()?))
                    }
                    Some(TokenType::Class) if named_follows(self, 1) && !matches!(self.tokens.get(self.pos + 1).map(|t| t.lexeme.as_str()), Some("extends")) => {
                        Ok(ExportDecl::DefaultDeclaration(self.parse_statement()?))
                    }
                    _ => {
                        let anonymous_function = matches!(self.current().map(|t| &t.token_type), Some(TokenType::Function))
                            || (self.current().map(|t| &t.token_type) == Some(&TokenType::Async) && self.peek() == Some(&TokenType::Function));
                        if self.current().map(|t| &t.token_type) == Some(&TokenType::Class) {
                            let mut class = Expression::ClassExpr(self.parse_class_expr()?);
                            name_anonymous_function(&mut class, "default");
                            return Ok(ExportDecl::Default(class));
                        }
                        let mut expression = if anonymous_function {
                            if self.current().map(|t| &t.token_type) == Some(&TokenType::Async) {
                                self.advance();
                                Expression::FunctionExpr(self.parse_function_expr_with_async(true)?)
                            } else {
                                Expression::FunctionExpr(self.parse_function_expr()?)
                            }
                        } else {
                            self.parse_expression_no_comma()?
                        };
                        if anonymous_function && let Expression::FunctionExpr(function) = expression {
                            let function = FunctionDeclStmt {
                                id: function.id,
                                span: function.span,
                                name: "__liora_default".to_string(),
                                params: function.params,
                                body: function.body,
                                is_generator: function.is_generator,
                                is_async: function.is_async,
                                contains_arrow: function.contains_arrow,
                                has_eval: function.has_eval,
                                source: function.source,
                                annex_b: false,
                            };
                            return Ok(ExportDecl::DefaultDeclaration(Statement::FunctionDecl(function)));
                        }
                        name_anonymous_function(&mut expression, "default");
                        self.end_statement()?;
                        Ok(ExportDecl::Default(expression))
                    }
                }
            }
            _ => Ok(ExportDecl::Declaration(self.parse_statement()?)),
        }
    }

    fn parse_statement(&mut self) -> Result<Statement, ParseError> {
        self.check_recursion()?;
        let stmt = self.parse_statement_inner()?;
        self.end_recursion();
        Ok(stmt)
    }

    fn parse_statement_inner(&mut self) -> Result<Statement, ParseError> {
        let substatement = std::mem::take(&mut self.substatement);
        let using_forbidden = std::mem::take(&mut self.using.forbidden) || substatement;
        if let Some(is_await) = self.using_ahead() {
            if using_forbidden {
                return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "a using declaration is not allowed here".to_string(), span: self.current().map(|t| t.span) });
            }
            return self.parse_using_decl(is_await, false);
        }
        let token = self
            .current()
            .ok_or_else(|| ParseError {
                code: ErrorCode::ParseUnexpectedEof,
                message: "unexpected end of input".to_string(),
                span: None,
            })?
            .clone();

        if token.token_type == TokenType::Identifier
            && token.lexeme == "async"
            && matches!(self.peek(), Some(TokenType::Function))
        {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "escaped async keyword is not allowed".to_string(),
                span: Some(token.span),
            });
        }

        if matches!(&token.token_type, TokenType::Identifier | TokenType::Await | TokenType::Yield | TokenType::Async | TokenType::Let)
            && matches!(self.peek(), Some(TokenType::Colon))
        {
            return self.parse_labeled_statement();
        }

        match &token.token_type {
            TokenType::Function => self.parse_function_decl(),
            TokenType::Async => {
                if matches!(self.peek(), Some(TokenType::Function)) && !self.line_break_before(self.pos + 1) {
                    self.advance();
                    self.parse_function_decl_with_async(true)
                } else {
                    self.parse_expression_statement()
                }
            }
            TokenType::Class => self.parse_class_decl(),
            TokenType::Return => self.parse_return(),
            TokenType::Throw => self.parse_throw(),
            TokenType::Break => self.parse_break(),
            TokenType::Continue => self.parse_continue(),
            TokenType::If => self.parse_if(),
            TokenType::With => self.parse_with(),
            TokenType::While => self.parse_while(),
            TokenType::Do => self.parse_do_while(),
            TokenType::For => self.parse_for(),
            TokenType::Var => self.parse_var_decl(),
            TokenType::Let if self.let_declares(substatement) => self.parse_let_decl(),
            TokenType::Debugger => {
                let span = self.expect_span(TokenType::Debugger)?;
                self.end_statement()?;
                Ok(Statement::Empty(crate::frontend::ast::EmptyStmt { id: self.next_id(), span }))
            }
            TokenType::Const => self.parse_const_decl(),
            TokenType::Try => self.parse_try(),
            TokenType::Switch => self.parse_switch(),
            TokenType::LeftBrace => self.parse_block(),
            TokenType::Semicolon => {
                let span = self.expect_span(TokenType::Semicolon)?;
                Ok(Statement::Empty(crate::frontend::ast::EmptyStmt {
                    id: self.next_id(),
                    span,
                }))
            }
            _ => self.parse_expression_statement(),
        }
    }

    /// A statement that is the body of another: a `let` there declares nothing unless a `[` follows.
    fn parse_substatement(&mut self) -> Result<Statement, ParseError> {
        self.substatement = true;
        self.parse_statement()
    }

    /// Whether the `let` here starts a lexical declaration and not the identifier of that name.
    fn let_declares(&self, substatement: bool) -> bool {
        let Some(next) = self.tokens.get(self.pos + 1) else {
            return false;
        };
        let begins = matches!(
            next.token_type,
            TokenType::Identifier | TokenType::Yield | TokenType::Await | TokenType::Async | TokenType::Let | TokenType::LeftBracket | TokenType::LeftBrace
        );
        let line_break = self.current().is_some_and(|t| t.span.end.line < next.span.start.line);
        begins && !(substatement && line_break && next.token_type != TokenType::LeftBracket)
    }

    fn parse_labeled_statement(&mut self) -> Result<Statement, ParseError> {
        let (label, start_span) = self.label_identifier()?;
        if self.async_depth > 0 && label == "await" {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "await is reserved in async functions".to_string(),
                span: Some(start_span),
            });
        }
        if self.generator_depth > 0 && label == "yield" {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "yield is reserved in generator functions".to_string(),
                span: Some(start_span),
            });
        }
        self.expect(TokenType::Colon)?;
        let body = if self.current().is_some_and(|token| token.token_type == TokenType::Let)
            && self.tokens.get(self.pos + 1).is_some_and(|next| {
                next.token_type != TokenType::LeftBracket
                    && self.current().is_some_and(|token| token.span.end.line < next.span.start.line)
            })
        {
            let token = self.current().cloned().expect("current let token");
            self.advance();
            Box::new(Statement::Expression(ExpressionStmt {
                id: self.next_id(),
                span: token.span,
                expression: Box::new(Expression::Identifier(IdentifierExpr {
                    id: self.next_id(),
                    span: token.span,
                    name: "let".to_string(),
                })),
            }))
        } else {
            Box::new(self.parse_substatement()?)
        };
        let span = start_span.merge(body.span());
        Ok(Statement::Labeled(LabeledStmt {
            id: self.next_id(),
            span,
            label,
            body,
        }))
    }

    fn parse_block(&mut self) -> Result<Statement, ParseError> {
        let no_in = std::mem::replace(&mut self.no_in, false);
        let parsed = self.parse_block_inner();
        self.no_in = no_in;
        parsed
    }

    fn parse_block_inner(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::LeftBrace)?;
        let id = self.next_id();
        let wrapper = std::mem::take(&mut self.using.wrapper_body);
        let seen = self.using.seen;

        let mut body = Vec::new();
        while !matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::RightBrace) | None
        ) {
            self.using.forbidden = wrapper;
            body.push(self.parse_statement()?);
        }

        let end_token = self.expect(TokenType::RightBrace)?;
        let span = start_span.merge(end_token.span);
        let body = self.dispose_scope(body, seen, span);

        Ok(Statement::Block(BlockStmt { id, span, body }))
    }

    /// The span a function's text starts at: its `async` when it has one.
    fn function_start(&mut self, is_async: bool) -> Result<Span, ParseError> {
        let before = if is_async { self.pos.checked_sub(1).and_then(|at| self.tokens.get(at)).map(|t| t.span) } else { None };
        let start = self.expect_span(TokenType::Function)?;
        Ok(before.unwrap_or(start))
    }

    fn parse_function_decl(&mut self) -> Result<Statement, ParseError> {
        self.parse_function_decl_with_async(false)
    }

    fn parse_function_decl_with_async(&mut self, is_async: bool) -> Result<Statement, ParseError> {
        let start_span = self.function_start(is_async)?;
        let id = self.next_id();
        let is_generator = self.optional(TokenType::Multiply);

        let (name, _) = self.expect_binding_identifier()?;

        self.expect(TokenType::LeftParen)?;
        let params_start_index = self.pos;
        let evals_before = self.eval_calls;
        let (params, right_paren) = self.parse_function_params(is_generator, is_async)?;
        if is_async && self.has_await_token_between(params_start_index, self.pos - 1) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "await is reserved in async function parameter lists".to_string(),
                span: Some(right_paren.span),
            });
        }
        if is_async && self.has_super_token_between(params_start_index, self.pos - 1) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "super is not allowed in async function parameter lists".to_string(),
                span: Some(right_paren.span),
            });
        }

        let depths = self.enter_function(is_generator, is_async);
        let arrows_before = self.arrow_count;
        self.using.wrapper_body = matches!(name.as_str(), "__liora_script__" | "__liora_eval__");
        let body = self.function_body()?;
        let contains_arrow = self.arrow_count != arrows_before;
        let has_eval = self.eval_calls != evals_before;
        self.eval_calls = evals_before;
        self.leave_function(depths);
        let span = start_span.merge(body.span());

        let body = self.settle_body(body, None, &params, (start_span.start, LaterKind::Expression, id), (is_generator, is_async, false));
        Ok(Statement::FunctionDecl(FunctionDeclStmt {
            id,
            span,
            name,
            params,
            body,
            is_generator,
            is_async,
            contains_arrow,
            has_eval,
            source: Some(self.source.clone()),
            annex_b: false,
        }))
    }

    fn parse_params(&mut self) -> Result<Vec<crate::frontend::ast::Param>, ParseError> {
        let mut params = Vec::new();
        loop {
            if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Spread)
            ) {
                self.advance();
                let (binding, _) = self.parse_binding()?;
                match binding {
                    Binding::Ident(name) => params.push(crate::frontend::ast::Param::Rest(name)),
                    pattern => params.push(crate::frontend::ast::Param::RestPattern(pattern)),
                }
                break;
            }
            if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::LeftBrace) | Some(TokenType::LeftBracket)
            ) {
                let (binding, _) = self.parse_binding()?;
                let default_expr = if self.optional(TokenType::Assign) {
                    Some(Box::new(self.parse_assignment_expression_allow_in()?))
                } else {
                    None
                };
                match binding {
                    Binding::ObjectPattern(props) => {
                        if let Some(expr) = default_expr {
                            params.push(crate::frontend::ast::Param::ObjectPatternDefault(
                                props, expr,
                            ));
                        } else {
                            params.push(crate::frontend::ast::Param::ObjectPattern(props));
                        }
                    }
                    Binding::ArrayPattern(elems) => {
                        if let Some(expr) = default_expr {
                            params.push(crate::frontend::ast::Param::ArrayPatternDefault(
                                elems, expr,
                            ));
                        } else {
                            params.push(crate::frontend::ast::Param::ArrayPattern(elems));
                        }
                    }
                    Binding::Ident(_) | Binding::Target(_) => {
                        unreachable!("parse_binding starting with brace or bracket returns pattern")
                    }
                }
                if !self.optional(TokenType::Comma) {
                    break;
                }
                continue;
            }
            // `async`, `await` (outside async code) and `yield` (outside
            // generators) are ordinary parameter names.
            if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Identifier | TokenType::Async | TokenType::Await | TokenType::Yield | TokenType::Let)
            ) {
                let (name, _) = self.expect_binding_identifier()?;
                if self.optional(TokenType::Assign) {
                    let mut default_expr = self.parse_assignment_expression_allow_in()?;
                    crate::frontend::ast::name_anonymous_function(&mut default_expr, &name);
                    params.push(crate::frontend::ast::Param::Default(
                        name,
                        Box::new(default_expr),
                    ));
                } else {
                    params.push(crate::frontend::ast::Param::Ident(name));
                }
                if !self.optional(TokenType::Comma) {
                    break;
                }
            } else {
                break;
            }
        }
        Ok(params)
    }

    fn parse_object_method_expression(
        &mut self,
        start_span: Span,
        method_name: Option<String>,
        is_generator: bool,
        is_async: bool,
    ) -> Result<Expression, ParseError> {
        let paren = self.expect_span(TokenType::LeftParen)?;
        let first_id = NodeId(self.next_id);
        let params_start_index = self.pos;
        let evals_before = self.eval_calls;
        let (params, right_paren) = self.parse_function_params(is_generator, is_async)?;
        if is_async && self.has_await_token_between(params_start_index, self.pos - 1) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "await is reserved in async function parameter lists".to_string(),
                span: Some(right_paren.span),
            });
        }
        let depths = self.enter_function(is_generator, is_async);
        let arrows_before = self.arrow_count;
        let body = self.function_body()?;
        let contains_arrow = self.arrow_count != arrows_before;
        let has_eval = self.eval_calls != evals_before;
        self.eval_calls = evals_before;
        self.leave_function(depths);
        let span = start_span.merge(body.span());
        let body = self.settle_body(body, None, &params, (paren.start, LaterKind::Method, first_id), (is_generator, is_async, false));
        Ok(Expression::FunctionExpr(FunctionExprData {
            class_ctor: false,
            id: self.next_id(),
            span,
            name: method_name,
            params,
            body,
            is_generator,
            is_async,
            // A method's name is not a binding inside it.
            inferred_name: true,
            is_arrow: false,
            is_method: true,
            contains_arrow,
            has_eval,
            source: Some(self.source.clone()),
        }))
    }

    fn parse_function_expr(
        &mut self,
    ) -> Result<crate::frontend::ast::FunctionExprData, ParseError> {
        self.parse_function_expr_with_async(false)
    }

    fn parse_function_expr_with_async(
        &mut self,
        is_async: bool,
    ) -> Result<crate::frontend::ast::FunctionExprData, ParseError> {
        let reread = std::mem::take(&mut self.reread);
        let at_once = self.called_at_once(self.pos - usize::from(is_async));
        let start_span = self.function_start(is_async)?;
        let id = self.next_id();
        let is_generator = self.optional(TokenType::Multiply);
        let name = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Identifier | TokenType::Yield | TokenType::Await | TokenType::Async | TokenType::Let)
        ) {
            let token = self.advance_take();
            let word = token.lexeme.to_string();
            if self.escaped_reserved_word(&token) || (!reread && ((word == "yield" && is_generator) || (word == "await" && is_async))) {
                return Err(self.reserved_word_error(&token));
            }
            Some(word)
        } else {
            None
        };
        self.expect(TokenType::LeftParen)?;
        let params_start_index = self.pos;
        let evals_before = self.eval_calls;
        let (params, right_paren) = self.parse_function_params(is_generator, is_async)?;
        if is_async && self.has_await_token_between(params_start_index, self.pos - 1) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "await is reserved in async function parameter lists".to_string(),
                span: Some(right_paren.span),
            });
        }
        if is_async && self.has_super_token_between(params_start_index, self.pos - 1) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "super is not allowed in async function parameter lists".to_string(),
                span: Some(right_paren.span),
            });
        }
        let depths = self.enter_function(is_generator, is_async);
        let arrows_before = self.arrow_count;
        let body = self.function_body()?;
        let contains_arrow = self.arrow_count != arrows_before;
        let has_eval = self.eval_calls != evals_before;
        self.eval_calls = evals_before;
        self.leave_function(depths);
        let span = start_span.merge(body.span());
        let body = if at_once {
            std::rc::Rc::new(body)
        } else {
            self.settle_body(body, name.as_deref(), &params, (start_span.start, LaterKind::Expression, id), (is_generator, is_async, false))
        };
        Ok(crate::frontend::ast::FunctionExprData {
            class_ctor: false,
            id,
            span,
            name,
            params,
            body,
            is_generator,
            is_async,
            inferred_name: false,
            is_arrow: false,
            is_method: false,
            contains_arrow,
            has_eval,
            source: Some(self.source.clone()),
        })
    }

    /// Early errors of a class static block: `return`, duplicate labels,
    /// `arguments`, and `await`/`yield` (which the enclosing function's kind
    /// does not allow inside the block). The checks are syntactic and
    /// conservative: nested functions are not entered.
    fn await_reserved_by_block(&self) -> bool {
        self.static_block && !self.using.arrow_awaits
    }

    fn check_static_block(&self, start: usize, end: usize, block: &Statement) -> Result<(), ParseError> {
        fn walk(statement: &Statement, labels: &mut Vec<String>) -> Option<Span> {
            match statement {
                Statement::Return(r) => Some(r.span),
                Statement::Block(b) => b.body.iter().find_map(|s| walk(s, labels)),
                Statement::If(i) => walk(&i.then_branch, labels).or_else(|| i.else_branch.as_deref().and_then(|e| walk(e, labels))),
                Statement::Labeled(l) => {
                    if labels.contains(&l.label) {
                        return Some(l.span);
                    }
                    labels.push(l.label.clone());
                    let found = walk(&l.body, labels);
                    labels.pop();
                    found
                }
                _ => None,
            }
        }
        let mut labels = Vec::new();
        if let Some(span) = walk(block, &mut labels) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "invalid statement in a class static block".to_string(),
                span: Some(span),
            });
        }
        let outer_generator = self.generator_depth > 0;
        let mut after_dot = false;
        for token in self.tokens.range(start, end) {
            if std::mem::replace(&mut after_dot, token.token_type == TokenType::Dot) {
                continue;
            }
            let word = token.lexeme.as_str();
            let forbidden = match word {
                "yield" => outer_generator || matches!(token.token_type, TokenType::Yield),
                _ => false,
            };
            if forbidden {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: format!("'{word}' is not allowed in a class static block"),
                    span: Some(token.span),
                });
            }
        }
        Ok(())
    }

    /// Class bodies are strict code: a method's body starts with `"use strict"`,
    /// so its nested functions are strict too. The directive carries the reserved
    /// id `u32::MAX`: it is not written in the source, so the early errors that
    /// apply to a written directive (non-simple parameters) do not apply to it.
    fn class_code_block(&mut self, body: Statement) -> Statement {
        match body {
            Statement::Block(mut block) => {
                let span = block.span;
                let directive = Statement::Expression(ExpressionStmt {
                    id: crate::frontend::ast::NodeId(u32::MAX),
                    span,
                    expression: Box::new(Expression::Literal(LiteralExpr {
                        id: crate::frontend::ast::NodeId(u32::MAX),
                        span,
                        value: LiteralValue::String("use strict".to_string()),
                        legacy_octal: false,
                    })),
                });
                block.body.insert(0, directive);
                Statement::Block(block)
            }
            other => other,
        }
    }

    fn parse_class_body(&mut self) -> Result<ClassBody, ParseError> {
        let no_in = std::mem::replace(&mut self.no_in, false);
        let declared = self.declared_private_names();
        let class = if declared.is_empty() { 0 } else { CLASSES_READ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) };
        self.private_scopes.push((class, declared));
        let parsed = self.parse_class_body_inner();
        self.private_scopes.pop();
        self.no_in = no_in;
        parsed
    }

    /// The private names the class body at the current `{` declares: those at its own depth that
    /// are not read through `.`, `?.` or `in`.
    fn declared_private_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut depth = 0usize;
        let mut index = self.pos;
        while let Some(token) = self.tokens.get(index) {
            match token.token_type {
                TokenType::LeftBrace => depth += 1,
                TokenType::RightBrace => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                TokenType::Hash if depth == 1 => {
                    let after_access = index > 0
                        && self.tokens.get(index - 1).is_some_and(|before| matches!(before.token_type, TokenType::Dot | TokenType::OptionalChaining));
                    let name = self.tokens.get(index + 1);
                    let tested = self.tokens.get(index + 2).is_some_and(|next| next.token_type == TokenType::In);
                    if let Some(name) = name.filter(|_| !after_access && !tested) {
                        names.push(name.lexeme.to_string());
                    }
                }
                _ => {}
            }
            index += 1;
        }
        names
    }

    /// The key of a private name read here: of the innermost class that declares it.
    fn private_key(&self, name: &str) -> String {
        match self.private_scopes.iter().rev().find(|(_, declared)| declared.iter().any(|own| own == name)) {
            Some((class, _)) => format!("__liora_#{name}@{class}"),
            None => format!("__liora_#{name}"),
        }
    }

    fn parse_class_body_inner(&mut self) -> Result<ClassBody, ParseError> {
        use crate::frontend::ast::{ClassBody, ClassMember, ClassMemberKey, ClassMemberKind};
        let start_span = self.expect_span(TokenType::LeftBrace)?;
        let mut members = Vec::new();
        let mut field_eval = false;
        while !matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::RightBrace) | None
        ) {
            if self.optional(TokenType::Semicolon) {
                continue;
            }
            let member_span_start = self.current().map(|t| t.span).unwrap_or(start_span);

            let is_static = self.current().is_some_and(|t| self.is_modifier(t, "static"))
                && !matches!(
                    self.peek(),
                    Some(TokenType::LeftParen)
                        | Some(TokenType::Semicolon)
                        | Some(TokenType::RightBrace)
                        | Some(TokenType::Assign)
                        | None
                );
            if is_static {
                self.advance();
            }

            // `static { ... }`: a static block runs once, in order with the static
            // fields, as an immediately called function stored under a hidden key.
            if is_static && matches!(self.current().map(|t| &t.token_type), Some(TokenType::LeftBrace)) {
                let block_start = self.pos;
                self.token_pins += 1;
                let outer_static = std::mem::replace(&mut self.static_block, true);
                let block = self.parse_block();
                self.static_block = outer_static;
                self.token_pins -= 1;
                let block = block?;
                self.check_static_block(block_start, self.pos, &block)?;
                let block_span = block.span();
                // An arrow: `this` in the block is the class.
                let block_fn = ArrowFunctionExpr {
                    id: self.next_id(),
                    span: block_span,
                    params: Vec::new(),
                    body: ArrowBody::Block(std::rc::Rc::new(block)),
                    is_async: false,
                    name: None,
                    has_eval: false,
                    source: Some(self.source.clone()),
                };
                let init = Expression::Call(crate::frontend::ast::CallExpr {
                    id: self.next_id(),
                    span: block_span,
                    callee: Box::new(Expression::ArrowFunction(block_fn)),
                    args: Vec::new(),
                    optional: false,
                });
                members.push(ClassMember {
                    span: member_span_start.merge(block_span),
                    key: ClassMemberKey::Ident(format!("__liora_static_block_{}", members.len())),
                    kind: ClassMemberKind::Field(Some(Box::new(init))),
                    is_static: true,
                });
                continue;
            }

            // A method's source text starts after `static`, at its own modifiers.
            let method_source_start = self.current().map(|t| t.span).unwrap_or(member_span_start);
            let mut method_is_async = false;
            let mut method_is_generator = false;
            let async_prefix = self.current().is_some_and(|t| t.token_type == TokenType::Async)
                && !self.line_break_before(self.pos + 1)
                && !matches!(
                    self.peek(),
                    Some(TokenType::LeftParen)
                        | Some(TokenType::Semicolon)
                        | Some(TokenType::RightBrace)
                        | Some(TokenType::Assign)
                        | Some(TokenType::Eof)
                        | None
                );
            if async_prefix {
                method_is_async = true;
                self.advance();
                method_is_generator = self.optional(TokenType::Multiply);
            } else if self.optional(TokenType::Multiply) {
                method_is_generator = true;
            }

            let is_get = !method_is_async
                && !method_is_generator
                && self.current().is_some_and(|t| self.is_modifier(t, "get"))
                && !matches!(self.peek(), Some(TokenType::LeftParen) | Some(TokenType::Assign) | Some(TokenType::Semicolon) | Some(TokenType::RightBrace) | Some(TokenType::Multiply));
            let is_set = !method_is_async
                && !method_is_generator
                && self.current().is_some_and(|t| self.is_modifier(t, "set"))
                && !matches!(self.peek(), Some(TokenType::LeftParen) | Some(TokenType::Assign) | Some(TokenType::Semicolon) | Some(TokenType::RightBrace) | Some(TokenType::Multiply));

            if is_get || is_set {
                self.advance();
            }

            let key = if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::LeftBracket)
            ) {
                self.advance();
                let expr = self.parse_expression()?;
                self.expect(TokenType::RightBracket)?;
                ClassMemberKey::Computed(Box::new(expr))
            } else if matches!(self.current().map(|t| &t.token_type), Some(TokenType::Hash)) {
                // Keyed as `#name`, as `obj.#name` accesses it, apart from `name`.
                let name = self.expect_private_name()?;
                let private_name = self.private_key(&name.lexeme);
                ClassMemberKey::PrivateIdent(private_name)
            } else {
                let name = self.parse_property_key_name()?;
                ClassMemberKey::Ident(name)
            };

            if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::LeftParen)
            ) {
                let paren = self.expect_span(TokenType::LeftParen)?;
                let first_id = NodeId(self.next_id);
                let evals_before = self.eval_calls;
                let (params, _) = self.parse_function_params(method_is_generator, method_is_async)?;
                let depths = self.enter_function(method_is_generator, method_is_async);
                let arrows_before = self.arrow_count;
                let parsed = self.function_body()?;
                let body = self.class_code_block(parsed);
                let contains_arrow = self.arrow_count != arrows_before;
                let has_eval = self.eval_calls != evals_before;
                self.eval_calls = evals_before;
                self.leave_function(depths);
                let fe_span = method_source_start.merge(body.span());
                let fe_id = self.next_id();
                let is_constructor = !is_static && matches!(&key, ClassMemberKey::Ident(name) if name == "constructor");
                let body = if is_constructor {
                    // The class's fields go into it.
                    std::rc::Rc::new(body)
                } else {
                    self.settle_body(body, None, &params, (paren.start, LaterKind::ClassMethod, first_id), (method_is_generator, method_is_async, false))
                };
                let own_name = match &key {
                    _ if is_constructor => None,
                    ClassMemberKey::Ident(name) => Some(name.clone()),
                    ClassMemberKey::PrivateIdent(name) => Some(crate::frontend::ast::private_source_name(name).to_string()),
                    ClassMemberKey::Computed(_) => None,
                };
                let own_name = own_name.map(|name| if is_get { format!("get {name}") } else if is_set { format!("set {name}") } else { name });
                let fe = FunctionExprData {
                    class_ctor: is_constructor,
                    id: fe_id,
                    span: fe_span,
                    inferred_name: own_name.is_some(),
                    name: own_name,
                    params,
                    body,
                    is_generator: method_is_generator,
                    is_async: method_is_async,
                    is_arrow: false,
                    is_method: !is_constructor,
                    contains_arrow,
                    has_eval,
                    source: Some(self.source.clone()),
                };
                let kind = if is_get {
                    ClassMemberKind::Get(fe)
                } else if is_set {
                    ClassMemberKind::Set(fe)
                } else {
                    ClassMemberKind::Method(fe)
                };
                let member_span = member_span_start.merge(fe_span);
                members.push(ClassMember {
                    span: member_span,
                    key,
                    kind,
                    is_static,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Assign)
            ) {
                self.advance();
                let evals_before = self.eval_calls;
                let mut init = self.parse_expression()?;
                field_eval |= !is_static && self.eval_calls != evals_before;
                self.end_statement()?;
                match &key {
                    ClassMemberKey::Ident(name) => name_anonymous_function(&mut init, name),
                    ClassMemberKey::PrivateIdent(name) => name_anonymous_function(&mut init, crate::frontend::ast::private_source_name(name)),
                    ClassMemberKey::Computed(_) => {}
                }
                let member_span = member_span_start.merge(init.span());
                members.push(ClassMember {
                    span: member_span,
                    key,
                    kind: ClassMemberKind::Field(Some(Box::new(init))),
                    is_static,
                });
            } else {
                self.end_statement()?;
                members.push(ClassMember {
                    span: member_span_start,
                    key,
                    kind: ClassMemberKind::Field(None),
                    is_static,
                });
            }
        }
        let end_span = self.expect_span(TokenType::RightBrace)?;
        let body_span = start_span.merge(end_span);
        Ok(ClassBody {
            span: body_span,
            members,
            field_eval,
        })
    }

    fn parse_property_key_name(&mut self) -> Result<String, ParseError> {
        match self.current().map(|t| t.token_type.clone()) {
            Some(TokenType::String | TokenType::Number | TokenType::BigInt) => Ok(self.parse_object_literal_static_key()?.0),
            Some(TokenType::Identifier) => Ok(self.advance_take().lexeme.to_string()),
            Some(ref tt) if is_keyword_token(tt) => Ok(self.advance_take().lexeme.to_string()),
            _ => Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: format!(
                    "expected property name, got {:?}",
                    self.current().map(|t| &t.token_type)
                ),
                span: self.current().map(|t| t.span),
            }),
        }
    }

    fn parse_object_literal_static_key(&mut self) -> Result<(String, bool, Span), ParseError> {
        let token = self
            .current()
            .ok_or_else(|| ParseError {
                code: ErrorCode::ParseUnexpectedEofExpected,
                message: "unexpected end in object literal".to_string(),
                span: None,
            })?
            .clone();
        let key_span = token.span;

        match token.token_type {
            TokenType::Identifier => {
                Ok((self.expect(TokenType::Identifier)?.lexeme.to_string(), true, key_span))
            }
            TokenType::Number => {
                // `{0x10: 1}` names property "16".
                let lexeme = self.expect(TokenType::Number)?.lexeme.to_string();
                let key = match numeric_literal(&lexeme) {
                    LiteralValue::Int(n) => n.to_string(),
                    LiteralValue::Number(n) => crate::runtime::value::number_to_js_string(n),
                    _ => lexeme,
                };
                Ok((key, false, key_span))
            }
            TokenType::BigInt => {
                let lexeme = self.expect(TokenType::BigInt)?.lexeme.to_string();
                Ok((bigint_literal_decimal(&lexeme), false, key_span))
            }
            TokenType::String => {
                let raw = self.expect(TokenType::String)?.lexeme.to_string();
                Ok((process_string_escapes(raw.get(1..raw.len().saturating_sub(1)).unwrap_or(&raw)), false, key_span))
            }
            _ if token.token_type.is_keyword() => {
                let key_token = self.expect_property_name()?;
                Ok((key_token.lexeme.to_string(), false, key_span))
            }
            _ => Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: format!(
                    "expected property name, got {:?}",
                    self.current().map(|t| &t.token_type)
                ),
                span: self.current().map(|t| t.span),
            }),
        }
    }

    fn parse_class_inner(
        &mut self,
        require_name: bool,
    ) -> Result<(Option<String>, Option<Box<Expression>>, ClassBody, Span), ParseError> {
        let start_span = self.expect_span(TokenType::Class)?;
        let name = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Identifier)
        ) || (self.async_depth == 0 && !self.await_reserved_by_block() && self.current().map(|t| &t.token_type) == Some(&TokenType::Await))
        {
            Some(self.advance_take().lexeme.to_string())
        } else if require_name {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "class declaration requires a name".to_string(),
                span: self.current().map(|t| t.span),
            });
        } else {
            None
        };
        let superclass = if self.optional(TokenType::Extends) {
            let first = self.current().map(|t| t.span.start);
            let heritage = if self.current().is_some_and(|t| t.token_type == TokenType::New) {
                let made = self.parse_new_operand()?;
                self.parse_postfix_continued(made)?
            } else {
                self.parse_postfix()?
            };
            let bare_arrow = matches!(&heritage, Expression::ArrowFunction(arrow) if Some(arrow.span.start) == first);
            if bare_arrow || matches!(heritage, Expression::PostfixIncrement(_) | Expression::PostfixDecrement(_)) {
                return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "a class heritage is a left-hand-side expression".to_string(), span: Some(heritage.span()) });
            }
            Some(Box::new(heritage))
        } else {
            None
        };
        let body = self.parse_class_body()?;
        let span = start_span.merge(body.span);
        Ok((name, superclass, body, span))
    }

    fn parse_class_expr(&mut self) -> Result<crate::frontend::ast::ClassExprData, ParseError> {
        let (name, superclass, body, span) = self.parse_class_inner(false)?;
        let id = self.next_id();
        Ok(crate::frontend::ast::ClassExprData {
            id,
            span,
            name,
            inferred_name: false,
            superclass,
            body,
        })
    }

    fn parse_class_decl(&mut self) -> Result<Statement, ParseError> {
        let (name, superclass, body, span) = self.parse_class_inner(true)?;
        let name = name.unwrap();
        let id = self.next_id();
        Ok(Statement::ClassDecl(crate::frontend::ast::ClassDeclStmt {
            id,
            span,
            name,
            superclass,
            body,
        }))
    }

    /// The parameters of a function whose own kind decides what `yield` and `await` mean in them.
    fn parse_function_params(&mut self, is_generator: bool, is_async: bool) -> Result<(Vec<Param>, Token), ParseError> {
        let depths = self.enter_function(is_generator, is_async);
        let params = self.parse_pinned_params();
        self.leave_function(depths);
        params
    }

    /// Inside a function of its own kind `yield` and `await` mean what that kind says,
    /// whatever surrounds it, except that a module reserves `await` everywhere.
    fn enter_function(&mut self, is_generator: bool, is_async: bool) -> (u32, u32, bool) {
        let outer = (self.generator_depth, self.async_depth, std::mem::take(&mut self.static_block));
        self.generator_depth = u32::from(is_generator);
        self.async_depth = self.module_floor + u32::from(is_async);
        outer
    }

    fn leave_function(&mut self, (generator, asynchronous, static_block): (u32, u32, bool)) {
        self.generator_depth = generator;
        self.async_depth = asynchronous;
        self.static_block = static_block;
    }

    /// Parameters and their `)`. Their tokens stay readable until the next `advance`.
    fn parse_pinned_params(&mut self) -> Result<(Vec<Param>, Token), ParseError> {
        self.token_pins += 1;
        let params = self.parse_params().and_then(|params| Ok((params, self.expect(TokenType::RightParen)?)));
        self.token_pins -= 1;
        params
    }

    fn try_arrow_params(&mut self) -> Option<Vec<Param>> {
        let saved = (self.pos, self.next_id, self.recursion_depth, self.links);
        let evals_before = self.eval_calls;
        if let Ok((params, _)) = self.parse_pinned_params()
            && matches!(self.current().map(|t| &t.token_type), Some(TokenType::Arrow))
            && !self.line_break_before(self.pos)
        {
            self.param_evals = self.eval_calls - evals_before;
            return Some(params);
        }
        (self.pos, self.next_id, self.recursion_depth, self.links) = saved;
        None
    }

    fn try_parse_arrow_function(&mut self) -> Result<Option<(Expression, Span)>, ParseError> {
        let saved_pos = self.pos;
        if !self.parens_precede_arrow(saved_pos) {
            return Ok(None);
        }
        let start_span = self.current().map(|t| t.span)
            .unwrap_or_else(|| Span::point(crate::diagnostics::Position::start()));
        self.advance();
        if let Some(params) = self.try_arrow_params() {
            self.advance();
            let at_once = self.called_at_once(saved_pos);
            return Ok(Some(self.parse_arrow_body(start_span, params, false, at_once)?));
        }
        self.pos = saved_pos;
        Ok(None)
    }

    fn parse_arrow_body(
        &mut self,
        start_span: Span,
        params: Vec<Param>,
        is_async: bool,
        at_once: bool,
    ) -> Result<(Expression, Span), ParseError> {
        self.arrow_count += 1;
        let param_evals = std::mem::take(&mut self.param_evals);
        let evals_before = self.eval_calls;
        let body_start = self.pos;
        let body = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::LeftBrace)
        ) {
            let first_id = NodeId(self.next_id);
            let outer = std::mem::replace(&mut self.using.arrow_awaits, self.static_block);
            let body = self.function_body();
            self.using.arrow_awaits = outer;
            let body = body?;
            ArrowBody::Block(if at_once {
                std::rc::Rc::new(body)
            } else {
                self.settle_body(body, None, &params, (start_span.start, LaterKind::Expression, first_id), (false, is_async, true))
            })
        } else {
            self.function_depth += 1;
            let outer = std::mem::replace(&mut self.using.arrow_awaits, self.static_block);
            let body = self.parse_expression_no_comma();
            self.using.arrow_awaits = outer;
            self.function_depth -= 1;
            ArrowBody::Expression(Box::new(body?))
        };
        let declares_var = (body_start..self.pos).any(|at| self.tokens.get(at).is_some_and(|token| token.token_type == TokenType::Var || token.lexeme == "arguments"));
        // The last token read: the span of `(a)` is that of `a`.
        let end_span = self.tokens.get(self.pos.wrapping_sub(1)).map_or(start_span, |token| token.span);
        let span = start_span.merge(end_span);
        Ok((
            Expression::ArrowFunction(ArrowFunctionExpr {
                id: self.next_id(),
                span,
                params,
                body,
                is_async,
                name: None,
                has_eval: self.eval_calls != evals_before || param_evals > 0 && !declares_var,
                source: Some(self.source.clone()),
            }),
            span,
        ))
    }

    fn try_parse_async_arrow_function(
        &mut self,
        async_span: Span,
    ) -> Result<Option<(Expression, Span)>, ParseError> {
        let saved_pos = self.pos;
        if self.line_break_before(saved_pos) {
            return Ok(None);
        }
        self.advance();
        self.async_depth += 1;
        let params = self.try_arrow_params();
        self.async_depth -= 1;
        if let Some(params) = params {
            self.advance();
            self.async_depth += 1;
            let result = self.parse_arrow_body(async_span, params, true, false);
            self.async_depth -= 1;
            return result.map(Some);
        }
        self.pos = saved_pos;
        Ok(None)
    }

    /// A substitution of a template, as an expression of the function around it.
    fn parse_substitution(&mut self, source: &str) -> Result<Expression, ParseError> {
        self.check_recursion()?;
        let mut inner = Parser::new(source);
        inner.recursion_depth = self.recursion_depth;
        inner.next_id = self.next_id;
        inner.generator_depth = self.generator_depth;
        inner.async_depth = self.async_depth;
        inner.module_floor = self.module_floor;
        inner.arrow_count = self.arrow_count;
        inner.private_scopes = std::mem::take(&mut self.private_scopes);
        let parsed = inner.parse_expression();
        self.private_scopes = std::mem::take(&mut inner.private_scopes);
        let expr = parsed?;
        if inner.current().is_some_and(|t| t.token_type != TokenType::Eof) {
            return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "unexpected token in a template substitution".to_string(), span: None });
        }
        self.next_id = inner.next_id;
        self.arrow_count = inner.arrow_count;
        self.links = self.links.max(inner.links);
        self.end_recursion();
        Ok(expr)
    }

    fn string_literal(&mut self, value: String, span: Span) -> Expression {
        Expression::Literal(LiteralExpr { id: self.next_id(), span, value: LiteralValue::String(value), legacy_octal: false })
    }

    /// The arguments of a call by a tagged template: its strings, the same array each time the
    /// place runs, then the substitutions.
    fn tagged_template_args(&mut self, raw: &str, span: Span) -> Result<Vec<CallArg>, ParseError> {
        static NEXT_PLACE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
        let (texts, sources) = split_template(raw);
        let place = NEXT_PLACE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (mut cooked, mut plain) = (Vec::with_capacity(texts.len()), Vec::with_capacity(texts.len()));
        for text in texts {
            cooked.push(ArrayElement::Expr(match cook(&text) {
                Some(value) => self.string_literal(value, span),
                None => {
                    let zero = Expression::Literal(LiteralExpr { id: self.next_id(), span, value: LiteralValue::Int(0), legacy_octal: false });
                    Expression::Unary(UnaryExpr { id: self.next_id(), span, op: UnaryOp::Void, argument: Box::new(zero) })
                }
            }));
            plain.push(ArrayElement::Expr(self.string_literal(lone::escape_plain(&text).into_owned(), span)));
        }
        let strings = |parser: &mut Self, extra: Vec<Expression>| {
            let place = Expression::Literal(LiteralExpr { id: parser.next_id(), span, value: LiteralValue::Int(place), legacy_octal: false });
            let callee = Expression::Identifier(IdentifierExpr { id: parser.next_id(), span, name: "__liora_template".to_string() });
            let args = std::iter::once(place).chain(extra).map(CallArg::Expr).collect();
            Expression::Call(CallExpr { id: parser.next_id(), span, callee: Box::new(callee), args, optional: false })
        };
        let known = strings(self, Vec::new());
        let lists = [cooked, plain].map(|elements| Expression::ArrayLiteral(ArrayLiteralExpr { id: self.next_id(), span, elements })).to_vec();
        let made = strings(self, lists);
        let first = Expression::Binary(BinaryExpr { id: self.next_id(), span, op: BinaryOp::NullishCoalescing, left: Box::new(known), right: Box::new(made) });
        let mut args = vec![CallArg::Expr(first)];
        for source in sources {
            args.push(CallArg::Expr(self.parse_substitution(&source)?));
        }
        Ok(args)
    }

    fn parse_template_literal(&mut self, raw: &str, span: Span) -> Result<Expression, ParseError> {
        let (texts, sources) = split_template(raw);
        let mut sources = sources.into_iter();
        let mut parts: Vec<Expression> = Vec::new();
        for text in texts {
            let text = cook(&text).ok_or_else(|| ParseError { code: ErrorCode::ParseUnexpectedToken, message: "invalid escape sequence in template".to_string(), span: Some(span) })?;
            if !text.is_empty() {
                parts.push(self.string_literal(text, span));
            }
            if let Some(source) = sources.next() {
                parts.push(self.parse_substitution(&source)?);
            }
        }

        if parts.is_empty() {
            return Ok(Expression::Literal(LiteralExpr {
                id: self.next_id(),
                span,
                value: LiteralValue::String(String::new()),
                legacy_octal: false,
            }));
        }

        // Each substitution becomes a string: fold everything onto a string,
        // starting with an empty one unless the template opens with text.
        let starts_with_text = matches!(&parts[0], Expression::Literal(LiteralExpr { value: LiteralValue::String(_), .. }));
        if parts.len() == 1 && starts_with_text {
            return Ok(parts.remove(0));
        }
        let mut result = if starts_with_text {
            parts.remove(0)
        } else {
            Expression::Literal(LiteralExpr { id: self.next_id(), span, value: LiteralValue::String(String::new()), legacy_octal: false })
        };
        for part in parts {
            result = Expression::Binary(BinaryExpr {
                id: self.next_id(),
                span,
                op: BinaryOp::Concat,
                left: Box::new(result),
                right: Box::new(part),
            });
        }

        Ok(result)
    }

    fn parse_return(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Return)?;
        let id = self.next_id();
        // A line break right after `return` ends the statement: it returns nothing.
        let line_break = self.line_break_before(self.pos);
        let argument = if line_break || matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Semicolon) | Some(TokenType::RightBrace)
        ) || self.current().is_none()
        {
            None
        } else {
            Some(Box::new(self.parse_expression()?))
        };

        self.end_statement()?;

        let end_span = argument.as_ref().map(|e| e.span()).unwrap_or(start_span);
        let span = start_span.merge(end_span);

        Ok(Statement::Return(ReturnStmt { id, span, argument }))
    }

    fn parse_throw(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Throw)?;
        let id = self.next_id();
        if self.line_break_before(self.pos) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "illegal newline after throw".to_string(),
                span: self.current().map(|t| t.span),
            });
        }
        let argument = Box::new(self.parse_expression()?);
        self.end_statement()?;
        let span = start_span.merge(argument.span());
        Ok(Statement::Throw(ThrowStmt { id, span, argument }))
    }

    fn parse_try(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Try)?;
        let id = self.next_id();
        let body = Box::new(self.parse_block()?);
        let (catch_param, catch_body) = if self.optional(TokenType::Catch) {
            if self.optional(TokenType::LeftParen) {
                let (binding, binding_span) = self.parse_binding()?;
                self.expect(TokenType::RightParen)?;
                let catch_statement = self.parse_block()?;
                match binding {
                    Binding::Ident(param_name) => {
                        (Some(param_name), Some(Box::new(catch_statement)))
                    }
                    pattern_binding => {
                        let synthetic_param_name = format!("__catch_param_{}", self.next_id().0);
                        let destructuring_declarator = VarDeclarator {
                            id: self.next_id(),
                            span: binding_span,
                            binding: pattern_binding,
                            init: Some(Box::new(Expression::Identifier(IdentifierExpr {
                                id: self.next_id(),
                                span: binding_span,
                                name: synthetic_param_name.clone(),
                            }))),
                        };
                        let destructuring_statement = Statement::LetDecl(LetDeclStmt {
                            id: self.next_id(),
                            span: binding_span,
                            declarations: vec![destructuring_declarator],
                        });

                        let rewritten_catch = Statement::Block(BlockStmt {
                            id: self.next_id(),
                            span: catch_statement.span(),
                            body: vec![destructuring_statement, catch_statement],
                        });
                        (Some(synthetic_param_name), Some(Box::new(rewritten_catch)))
                    }
                }
            } else {
                let catch = Box::new(self.parse_block()?);
                (None, Some(catch))
            }
        } else {
            (None, None)
        };
        let finally_body = if self.optional(TokenType::Finally) {
            Some(Box::new(self.parse_block()?))
        } else {
            None
        };
        if catch_body.is_none() && finally_body.is_none() {
            return Err(ParseError {
                code: ErrorCode::ParseTryNeedsCatchOrFinally,
                message: "try must have catch or finally".to_string(),
                span: Some(start_span),
            });
        }
        let span = finally_body
            .as_ref()
            .map(|f| f.span())
            .or_else(|| catch_body.as_ref().map(|c| c.span()))
            .map(|s| start_span.merge(s))
            .unwrap_or_else(|| start_span.merge(body.span()));
        Ok(Statement::Try(TryStmt {
            id,
            span,
            body,
            catch_param,
            catch_body,
            finally_body,
        }))
    }

    fn parse_switch(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Switch)?;
        let id = self.next_id();
        self.expect(TokenType::LeftParen)?;
        let discriminant = Box::new(self.parse_expression()?);
        self.expect(TokenType::RightParen)?;
        self.expect(TokenType::LeftBrace)?;

        let mut cases = Vec::new();
        loop {
            if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::RightBrace) | None
            ) {
                break;
            }
            let case_span = self.current().map(|t| t.span).unwrap_or(start_span);
            if self.optional(TokenType::Default) {
                self.expect(TokenType::Colon)?;
                let mut body = Vec::new();
                while !matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::RightBrace)
                        | Some(TokenType::Case)
                        | Some(TokenType::Default)
                        | None
                ) {
                    self.using.forbidden = true;
                    body.push(self.parse_statement()?);
                }
                cases.push(crate::frontend::ast::SwitchCase {
                    span: case_span,
                    test: None,
                    body,
                });
            } else if self.optional(TokenType::Case) {
                let test = Box::new(self.parse_expression()?);
                self.expect(TokenType::Colon)?;
                let mut body = Vec::new();
                while !matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::RightBrace)
                        | Some(TokenType::Case)
                        | Some(TokenType::Default)
                        | None
                ) {
                    self.using.forbidden = true;
                    body.push(self.parse_statement()?);
                }
                cases.push(crate::frontend::ast::SwitchCase {
                    span: case_span,
                    test: Some(test),
                    body,
                });
            } else {
                return Err(ParseError {
                    code: ErrorCode::ParseSwitchExpectedCaseOrDefault,
                    message: "expected case or default in switch".to_string(),
                    span: Some(case_span),
                });
            }
        }

        let end_token = self.expect(TokenType::RightBrace)?;
        let span = start_span.merge(end_token.span);

        Ok(Statement::Switch(crate::frontend::ast::SwitchStmt {
            id,
            span,
            discriminant,
            cases,
        }))
    }

    /// The label after `break` or `continue`, which has to be on the same line.
    fn label_identifier(&mut self) -> Result<(String, Span), ParseError> {
        if self.static_block && self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == "arguments") {
            let token = self.advance_take();
            return Ok((token.lexeme.to_string(), token.span));
        }
        self.expect_binding_identifier()
    }

    fn jump_label(&mut self) -> Result<Option<String>, ParseError> {
        let named = matches!(self.current().map(|t| &t.token_type), Some(TokenType::Identifier | TokenType::Yield | TokenType::Await | TokenType::Async | TokenType::Let));
        if named && !self.line_break_before(self.pos) { Ok(Some(self.label_identifier()?.0)) } else { Ok(None) }
    }

    fn parse_break(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Break)?;
        let id = self.next_id();
        let label = self.jump_label()?;
        self.end_statement()?;
        let span = start_span;
        Ok(Statement::Break(BreakStmt { id, span, label }))
    }

    fn parse_continue(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Continue)?;
        let id = self.next_id();
        let label = self.jump_label()?;
        self.end_statement()?;
        let span = start_span;
        Ok(Statement::Continue(ContinueStmt { id, span, label }))
    }

    fn parse_if(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::If)?;
        let id = self.next_id();

        self.expect(TokenType::LeftParen)?;
        let condition = Box::new(self.parse_expression()?);
        self.expect(TokenType::RightParen)?;

        let then_branch = Box::new(self.parse_substatement()?);

        let else_branch = if self.optional(TokenType::Else) {
            Some(Box::new(self.parse_substatement()?))
        } else {
            None
        };

        let end_span = else_branch
            .as_ref()
            .map(|s| s.span())
            .unwrap_or_else(|| then_branch.span());
        let span = start_span.merge(end_span);

        Ok(Statement::If(IfStmt {
            id,
            span,
            condition,
            then_branch,
            else_branch,
        }))
    }

    fn parse_with(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::With)?;
        let id = self.next_id();
        self.expect(TokenType::LeftParen)?;
        let object = Box::new(self.parse_expression()?);
        self.expect(TokenType::RightParen)?;
        let body = Box::new(self.parse_with_body_statement()?);
        let span = start_span.merge(body.span());
        Ok(Statement::With(WithStmt {
            id,
            span,
            object,
            body,
        }))
    }

    fn parse_with_body_statement(&mut self) -> Result<Statement, ParseError> {
        let current = self.current().ok_or_else(|| ParseError {
            code: ErrorCode::ParseUnexpectedEofExpected,
            message: "unexpected end after with statement".to_string(),
            span: None,
        })?;

        match current.token_type {
            TokenType::Const | TokenType::Class | TokenType::Function => {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: "declaration not allowed in with statement body".to_string(),
                    span: Some(current.span),
                });
            }
            TokenType::Async => {
                if matches!(self.peek(), Some(TokenType::Function)) {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "declaration not allowed in with statement body".to_string(),
                        span: Some(current.span),
                    });
                }
            }
            TokenType::Let => {
                let next = self.tokens.get(self.pos + 1).cloned();
                if let Some(next_token) = next {
                    let has_line_terminator = next_token.span.start.line > current.span.end.line;
                    if has_line_terminator {
                        if matches!(next_token.token_type, TokenType::LeftBracket) {
                            return Err(ParseError {
                                code: ErrorCode::ParseUnexpectedToken,
                                message: "declaration not allowed in with statement body"
                                    .to_string(),
                                span: Some(current.span),
                            });
                        }

                        let let_span = current.span;
                        self.advance();
                        let ident_expr = Expression::Identifier(IdentifierExpr {
                            id: self.next_id(),
                            span: let_span,
                            name: "let".to_string(),
                        });
                        let expr_stmt = Statement::Expression(ExpressionStmt {
                            id: self.next_id(),
                            span: let_span,
                            expression: Box::new(ident_expr),
                        });
                        return Ok(expr_stmt);
                    }
                }

                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: "declaration not allowed in with statement body".to_string(),
                    span: Some(current.span),
                });
            }
            _ => {}
        }

        self.parse_substatement()
    }

    fn parse_while(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::While)?;
        let id = self.next_id();

        self.expect(TokenType::LeftParen)?;
        let condition = Box::new(self.parse_expression()?);
        self.expect(TokenType::RightParen)?;

        let body = Box::new(self.parse_substatement()?);
        let span = start_span.merge(body.span());

        Ok(Statement::While(WhileStmt {
            id,
            span,
            condition,
            body,
        }))
    }

    fn parse_do_while(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Do)?;
        let id = self.next_id();

        let body = Box::new(self.parse_substatement()?);

        self.expect(TokenType::While)?;
        self.expect(TokenType::LeftParen)?;
        let condition = Box::new(self.parse_expression()?);
        let end_tok = self.expect(TokenType::RightParen)?;
        self.optional(TokenType::Semicolon);

        let span = start_span.merge(end_tok.span);

        Ok(Statement::DoWhile(DoWhileStmt {
            id,
            span,
            body,
            condition,
        }))
    }

    fn parse_for(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::For)?;
        let id = self.next_id();

        let is_await = if self.optional(TokenType::Await) {
            if self.async_depth == 0 {
                return Err(ParseError {
                    code: ErrorCode::ParseForInOfDecl,
                    message: "for await (...) is only valid in async functions".to_string(),
                    span: Some(start_span),
                });
            }
            true
        } else {
            false
        };

        self.expect(TokenType::LeftParen)?;
        if let Some(using_await) = self.for_using_ahead() {
            return self.parse_for_using(start_span, id, is_await, using_await);
        }

        let init = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Semicolon)
        ) {
            self.advance();
            None
        } else if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Var) | Some(TokenType::Const)
        ) || (self.current().is_some_and(|t| t.token_type == TokenType::Let) && self.let_declares(false)) {
            let decl_stmt = self.parse_for_in_of_decl()?;
            if matches!(self.current().map(|t| &t.token_type), Some(TokenType::In)) {
                return self.parse_for_in_of(start_span, id, decl_stmt, true, is_await);
            }
            if self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == "of" && !self.token_is_escaped(t)) {
                return self.parse_for_in_of(start_span, id, decl_stmt, false, is_await);
            }
            let (declarations, is_const) = match &decl_stmt {
                Statement::ConstDecl(decl) => (&decl.declarations, true),
                Statement::LetDecl(decl) => (&decl.declarations, false),
                Statement::VarDecl(decl) => (&decl.declarations, false),
                _ => unreachable!("a for head declaration"),
            };
            let bare_pattern = |d: &VarDeclarator| matches!(d.binding, Binding::ObjectPattern(_) | Binding::ArrayPattern(_));
            if let Some(missing) = declarations.iter().find(|d| d.init.is_none() && (is_const || bare_pattern(d))) {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: "missing initializer in declaration".to_string(),
                    span: Some(missing.span),
                });
            }
            self.optional(TokenType::Semicolon);
            Some(Box::new(decl_stmt))
        } else {
            self.no_in = true;
            self.cover_ok = true;
            let head_start = self.pos;
            let expr = self.parse_expression();
            self.no_in = false;
            self.cover_ok = false;
            let expr = expr?;
            let of_follows = self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == "of" && !self.token_is_escaped(t));
            self.finish_cover_head(&expr, matches!(self.current().map(|t| &t.token_type), Some(TokenType::In)) || of_follows)?;
            if matches!(self.current().map(|t| &t.token_type), Some(TokenType::In)) {
                return self.parse_for_in_of_expr(start_span, id, expr, true, is_await);
            }
            if self.current().is_some_and(|t| t.token_type == TokenType::Identifier && t.lexeme == "of" && !self.token_is_escaped(t)) {
                if !is_await && matches!(&expr, Expression::Identifier(name) if name.name == "async") && !self.is_parenthesized(&expr) && self.tokens.get(head_start).is_some_and(|token| !self.token_is_escaped(token)) {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "the head of a for-of may not start with async of".to_string(),
                        span: Some(expr.span()),
                    });
                }
                return self.parse_for_in_of_expr(start_span, id, expr, false, is_await);
            }
            let span = expr.span();
            self.expect(TokenType::Semicolon)?;
            Some(Box::new(Statement::Expression(ExpressionStmt {
                id: self.next_id(),
                span,
                expression: Box::new(expr),
            })))
        };

        let condition = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Semicolon)
        ) {
            None
        } else {
            Some(Box::new(self.parse_expression()?))
        };

        self.expect(TokenType::Semicolon)?;

        let update = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::RightParen)
        ) {
            None
        } else {
            Some(Box::new(self.parse_expression()?))
        };

        self.expect(TokenType::RightParen)?;

        if is_await {
            return Err(ParseError {
                code: ErrorCode::ParseForInOfDecl,
                message: "for await (...) requires an 'of' loop".to_string(),
                span: Some(start_span),
            });
        }

        let body = Box::new(self.parse_substatement()?);
        let span = start_span.merge(body.span());

        Ok(Statement::For(ForStmt {
            id,
            span,
            init,
            condition,
            update,
            body,
        }))
    }

    fn parse_for_in_of_decl(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.current().map(|t| t.span).unwrap_or_else(|| {
            crate::diagnostics::Span::point(crate::diagnostics::Position::start())
        });
        let id = self.next_id();
        let is_var = matches!(self.current().map(|t| &t.token_type), Some(TokenType::Var));
        let is_let = matches!(self.current().map(|t| &t.token_type), Some(TokenType::Let));
        let is_const = matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::Const)
        );
        if !is_var && !is_let && !is_const {
            return Err(ParseError {
                code: ErrorCode::ParseExpectedVarLetConst,
                message: "expected var, let, or const".to_string(),
                span: Some(start_span),
            });
        }
        self.advance();
        self.no_in = true;
        let declarations = self.parse_declarators_with_options(false);
        self.no_in = false;
        let declarations = declarations?;
        let span = declarations
            .last()
            .map(|d| start_span.merge(d.span))
            .unwrap_or(start_span);
        if is_var {
            Ok(Statement::VarDecl(VarDeclStmt {
                id,
                span,
                declarations,
            }))
        } else if is_let {
            Ok(Statement::LetDecl(LetDeclStmt {
                id,
                span,
                declarations,
            }))
        } else {
            Ok(Statement::ConstDecl(ConstDeclStmt {
                id,
                span,
                declarations,
            }))
        }
    }

    fn parse_for_in_of(
        &mut self,
        start_span: crate::diagnostics::Span,
        id: NodeId,
        decl_stmt: Statement,
        is_in: bool,
        is_await: bool,
    ) -> Result<Statement, ParseError> {
        if is_await && is_in {
            return Err(ParseError {
                code: ErrorCode::ParseForInOfDecl,
                message: "for await (...) does not support 'in' loops".to_string(),
                span: Some(start_span),
            });
        }
        let mut var_init = false;
        let left = match &decl_stmt {
            Statement::VarDecl(v) => {
                if v.declarations.len() != 1 {
                    return Err(ParseError {
                        code: ErrorCode::ParseForInOfDecl,
                        message: "for-in/for-of requires single declaration".to_string(),
                        span: Some(start_span),
                    });
                }
                let d = v.declarations.first().ok_or_else(|| ParseError {
                    code: ErrorCode::ParseForInOfDecl,
                    message: "for-in/for-of requires declaration".to_string(),
                    span: Some(start_span),
                })?;
                if d.init.is_some() && !(is_in && !is_await && matches!(&d.binding, crate::frontend::ast::Binding::Ident(_))) {
                    return Err(ParseError {
                        code: ErrorCode::ParseForInOfDecl,
                        message: "for-in/for-of declaration cannot have initializer".to_string(),
                        span: Some(d.span),
                    });
                }
                var_init = d.init.is_some();
                match &d.binding {
                    crate::frontend::ast::Binding::Ident(n) => {
                        crate::frontend::ast::ForInOfLeft::VarDecl(n.clone())
                    }
                    _ => crate::frontend::ast::ForInOfLeft::VarBinding(d.binding.clone()),
                }
            }
            Statement::LetDecl(l) => {
                if l.declarations.len() != 1 {
                    return Err(ParseError {
                        code: ErrorCode::ParseForInOfDecl,
                        message: "for-in/for-of requires single declaration".to_string(),
                        span: Some(start_span),
                    });
                }
                let d = l.declarations.first().ok_or_else(|| ParseError {
                    code: ErrorCode::ParseForInOfDecl,
                    message: "for-in/for-of requires declaration".to_string(),
                    span: Some(start_span),
                })?;
                if d.init.is_some() {
                    return Err(ParseError {
                        code: ErrorCode::ParseForInOfDecl,
                        message: "for-in/for-of declaration cannot have initializer".to_string(),
                        span: Some(d.span),
                    });
                }
                match &d.binding {
                    crate::frontend::ast::Binding::Ident(n) => {
                        crate::frontend::ast::ForInOfLeft::LetDecl(n.clone())
                    }
                    _ => crate::frontend::ast::ForInOfLeft::LetBinding(d.binding.clone()),
                }
            }
            Statement::ConstDecl(c) => {
                if c.declarations.len() != 1 {
                    return Err(ParseError {
                        code: ErrorCode::ParseForInOfDecl,
                        message: "for-in/for-of requires single declaration".to_string(),
                        span: Some(start_span),
                    });
                }
                let d = c.declarations.first().ok_or_else(|| ParseError {
                    code: ErrorCode::ParseForInOfDecl,
                    message: "for-in/for-of requires declaration".to_string(),
                    span: Some(start_span),
                })?;
                if d.init.is_some() {
                    return Err(ParseError {
                        code: ErrorCode::ParseForInOfDecl,
                        message: "for-in/for-of declaration cannot have initializer".to_string(),
                        span: Some(d.span),
                    });
                }
                match &d.binding {
                    crate::frontend::ast::Binding::Ident(n) => {
                        crate::frontend::ast::ForInOfLeft::ConstDecl(n.clone())
                    }
                    _ => crate::frontend::ast::ForInOfLeft::ConstBinding(d.binding.clone()),
                }
            }
            _ => {
                return Err(ParseError {
                    code: ErrorCode::ParseForInOfDecl,
                    message: "for-in/for-of left must be var/let/const declaration".to_string(),
                    span: Some(start_span),
                });
            }
        };
        self.expect(if is_in { TokenType::In } else { TokenType::Of })?;
        let mut right = Box::new(if is_in { self.parse_expression()? } else { self.parse_assignment_expression_allow_in()? });
        if var_init
            && let Statement::VarDecl(v) = &decl_stmt
            && let Some(d) = v.declarations.first()
            && let (Binding::Ident(name), Some(init)) = (&d.binding, &d.init)
        {
            let target = Expression::Identifier(IdentifierExpr { id: self.next_id(), span: d.span, name: name.clone() });
            let assign = Expression::Assign(AssignExpr { id: self.next_id(), span: d.span, left: Box::new(target), right: init.clone() });
            let span = d.span.merge(right.span());
            right = Box::new(Expression::Binary(BinaryExpr { id: self.next_id(), span, op: BinaryOp::Comma, left: Box::new(assign), right }));
        }
        self.expect(TokenType::RightParen)?;
        let body = Box::new(self.parse_substatement()?);
        let span = start_span.merge(body.span());
        if is_in {
            Ok(Statement::ForIn(crate::frontend::ast::ForInStmt {
                id,
                span,
                var_init,
                left,
                right,
                body,
            }))
        } else {
            Ok(Statement::ForOf(crate::frontend::ast::ForOfStmt {
                id,
                span,
                is_await,
                left,
                right,
                body,
            }))
        }
    }

    fn parse_for_in_of_expr(
        &mut self,
        start_span: crate::diagnostics::Span,
        id: NodeId,
        expr: Expression,
        is_in: bool,
        is_await: bool,
    ) -> Result<Statement, ParseError> {
        if is_await && is_in {
            return Err(ParseError {
                code: ErrorCode::ParseForInOfDecl,
                message: "for await (...) does not support 'in' loops".to_string(),
                span: Some(start_span),
            });
        }
        let left = match &expr {
            Expression::Identifier(e) => {
                self.check_simple_target(&expr, false)?;
                crate::frontend::ast::ForInOfLeft::Identifier(e.name.clone())
            }
            Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_) => crate::frontend::ast::ForInOfLeft::Pattern(self.assignment_pattern(&expr)?),
            _ => {
                self.check_simple_target(&expr, true)?;
                crate::frontend::ast::ForInOfLeft::Pattern(Binding::Target(Box::new(expr.clone())))
            }
        };
        self.expect(if is_in { TokenType::In } else { TokenType::Of })?;
        let right = Box::new(if is_in { self.parse_expression()? } else { self.parse_assignment_expression_allow_in()? });
        self.expect(TokenType::RightParen)?;
        let body = Box::new(self.parse_substatement()?);
        let span = start_span.merge(body.span());
        if is_in {
            Ok(Statement::ForIn(crate::frontend::ast::ForInStmt {
                id,
                span,
                var_init: false,
                left,
                right,
                body,
            }))
        } else {
            Ok(Statement::ForOf(crate::frontend::ast::ForOfStmt {
                id,
                span,
                is_await,
                left,
                right,
                body,
            }))
        }
    }

    fn parse_var_decl(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Var)?;
        let id = self.next_id();
        let declarations = self.parse_declarators_with_options(true)?;
        self.end_statement()?;
        let span = declarations
            .last()
            .map(|d| start_span.merge(d.span))
            .unwrap_or(start_span);
        Ok(Statement::VarDecl(VarDeclStmt {
            id,
            span,
            declarations,
        }))
    }

    fn parse_let_decl(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Let)?;
        let id = self.next_id();
        let declarations = self.parse_declarators_with_options(true)?;
        self.end_statement()?;
        let span = declarations
            .last()
            .map(|d| start_span.merge(d.span))
            .unwrap_or(start_span);
        Ok(Statement::LetDecl(LetDeclStmt {
            id,
            span,
            declarations,
        }))
    }

    fn parse_const_decl(&mut self) -> Result<Statement, ParseError> {
        let start_span = self.expect_span(TokenType::Const)?;
        let id = self.next_id();
        let declarations = self.parse_declarators_with_options(true)?;
        if let Some(missing) = declarations.iter().find(|d| d.init.is_none()) {
            return Err(ParseError {
                code: ErrorCode::ParseUnexpectedToken,
                message: "missing initializer in const declaration".to_string(),
                span: Some(missing.span),
            });
        }
        self.end_statement()?;
        let span = declarations
            .last()
            .map(|d| start_span.merge(d.span))
            .unwrap_or(start_span);
        Ok(Statement::ConstDecl(ConstDeclStmt {
            id,
            span,
            declarations,
        }))
    }

    fn parse_declarators_with_options(
        &mut self,
        require_pattern_initializer: bool,
    ) -> Result<Vec<VarDeclarator>, ParseError> {
        let mut decls = Vec::new();
        loop {
            let (binding, start_span) = self.parse_binding()?;

            let init = if self.optional(TokenType::Assign) {
                Some(Box::new(if self.no_in { self.parse_expression_prec(2)? } else { self.parse_assignment_expression_allow_in()? }))
            } else {
                None
            };

            let decl_span = init
                .as_ref()
                .map(|e| start_span.merge(e.span()))
                .unwrap_or(start_span);
            if require_pattern_initializer
                && matches!(
                    &binding,
                    Binding::ObjectPattern(_) | Binding::ArrayPattern(_)
                )
                && init.is_none()
            {
                return Err(ParseError {
                    code: ErrorCode::ParseForInOfDecl,
                    message: "destructuring declaration requires an initializer".to_string(),
                    span: Some(decl_span),
                });
            }

            let init = match (&binding, init) {
                (Binding::Ident(name), Some(mut init)) => {
                    crate::frontend::ast::name_anonymous_function(&mut init, name);
                    Some(init)
                }
                (_, init) => init,
            };
            decls.push(VarDeclarator {
                id: self.next_id(),
                span: decl_span,
                binding,
                init,
            });

            if !self.optional(TokenType::Comma) {
                break;
            }
        }
        Ok(decls)
    }

    fn parse_binding(&mut self) -> Result<(Binding, Span), ParseError> {
        self.check_recursion()?;
        let binding = self.parse_binding_inner();
        self.end_recursion();
        binding
    }

    fn parse_binding_inner(&mut self) -> Result<(Binding, Span), ParseError> {
        let start_span = self
            .current()
            .map(|t| t.span)
            .unwrap_or_else(|| Span::point(crate::diagnostics::Position::start()));
        if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::LeftBrace)
        ) {
            self.advance();
            let mut props = Vec::new();
            loop {
                if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::RightBrace)
                ) {
                    self.advance();
                    break;
                }
                if self.optional(TokenType::Spread) {
                    // `...rest` takes the remaining properties and comes last.
                    let name = self.expect_property_name()?;
                    props.push(ObjectPatternProp {
                        key: String::new(),
                        computed: None,
                        target: crate::frontend::ast::ObjectPatternTarget::Ident(name.lexeme.to_string()),
                        shorthand: false,
                        default_init: None,
                        rest: true,
                    });
                    self.expect(TokenType::RightBrace)?;
                    break;
                }
                // A string or number key needs a colon: `{"a": x}`, not `{"a"}`.
                // `[expr]: target` has a computed key, which always takes a colon.
                let computed = if self.optional(TokenType::LeftBracket) {
                    let expr = self.parse_assignment_expression_allow_in()?;
                    self.expect(TokenType::RightBracket)?;
                    self.expect(TokenType::Colon)?;
                    Some(Box::new(expr))
                } else {
                    None
                };
                let key_tok = if computed.is_some() {
                    None
                } else {
                    self.current().cloned()
                };
                let key = match &key_tok {
                    Some(tok) if matches!(tok.token_type, TokenType::String | TokenType::Number | TokenType::BigInt) => self.parse_object_literal_static_key()?.0,
                    Some(_) => self.expect_property_name()?.lexeme.to_string(),
                    None => String::new(),
                };
                let (target, shorthand, default_init) = if computed.is_some() || self.optional(TokenType::Colon) {
                    let (nested, _) = self.parse_binding()?;
                    let default_init = if self.optional(TokenType::Assign) {
                        let mut default_expr = self.parse_assignment_expression_allow_in()?;
                        if let Binding::Ident(name) = &nested {
                            name_anonymous_function(&mut default_expr, name);
                        }
                        Some(Box::new(default_expr))
                    } else {
                        None
                    };
                    let target = match &nested {
                        Binding::Ident(n) => {
                            crate::frontend::ast::ObjectPatternTarget::Ident(n.clone())
                        }
                        Binding::ObjectPattern(_) | Binding::ArrayPattern(_) | Binding::Target(_) => {
                            crate::frontend::ast::ObjectPatternTarget::Pattern(Box::new(nested))
                        }
                    };
                    (target, false, default_init)
                } else {
                    let key_tok = key_tok.ok_or_else(|| ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "object binding property needs a key".to_string(),
                        span: None,
                    })?;
                    if !matches!(
                        key_tok.token_type,
                        TokenType::Identifier
                            | TokenType::Yield
                            | TokenType::Async
                            | TokenType::Await
                    ) {
                        return Err(ParseError {
                            code: ErrorCode::ParseUnexpectedToken,
                            message: "object binding shorthand must be an identifier".to_string(),
                            span: Some(key_tok.span),
                        });
                    }
                    if self.escaped_reserved_word(&key_tok) {
                        return Err(self.reserved_word_error(&key_tok));
                    }
                    if (key == "yield" && self.generator_depth > 0) || (key == "await" && (self.async_depth > 0 || self.static_block && !self.using.arrow_awaits)) || (key == "arguments" && self.static_block) {
                        return Err(ParseError {
                            code: ErrorCode::ParseUnexpectedToken,
                            message: format!("'{key}' is reserved here"),
                            span: Some(key_tok.span),
                        });
                    }
                    let default_init = if self.optional(TokenType::Assign) {
                        let mut default_expr = self.parse_assignment_expression_allow_in()?;
                        name_anonymous_function(&mut default_expr, &key);
                        Some(Box::new(default_expr))
                    } else {
                        None
                    };
                    (
                        crate::frontend::ast::ObjectPatternTarget::Ident(key.clone()),
                        true,
                        default_init,
                    )
                };
                props.push(ObjectPatternProp {
                    key,
                    computed,
                    target,
                    shorthand,
                    default_init,
                    rest: false,
                });
                if !self.optional(TokenType::Comma) {
                    self.expect(TokenType::RightBrace)?;
                    break;
                }
            }
            let end_span = self.current().map(|t| t.span).unwrap_or(start_span);
            Ok((Binding::ObjectPattern(props), start_span.merge(end_span)))
        } else if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::LeftBracket)
        ) {
            self.advance();
            let mut elems = Vec::new();
            loop {
                if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::RightBracket)
                ) {
                    self.advance();
                    break;
                }
                if self.optional(TokenType::Comma) {
                    elems.push(ArrayPatternElem {
                        binding: None,
                        default_init: None,
                        rest: false,
                    });
                    continue;
                }
                if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::Spread)
                ) {
                    self.advance();
                    let (rest_binding, _) = self.parse_binding()?;
                    elems.push(ArrayPatternElem {
                        binding: Some(rest_binding),
                        default_init: None,
                        rest: true,
                    });
                    self.expect(TokenType::RightBracket)?;
                    break;
                }
                let binding = if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::Identifier)
                        | Some(TokenType::Yield)
                        | Some(TokenType::Async)
                        | Some(TokenType::Await)
                        | Some(TokenType::LeftBrace)
                        | Some(TokenType::LeftBracket)
                ) {
                    let (nested, _) = self.parse_binding()?;
                    Some(nested)
                } else {
                    return Err(ParseError {
                        code: ErrorCode::ParseExpectedIdentOrComma,
                        message: "expected identifier or comma in array pattern".to_string(),
                        span: self.current().map(|t| t.span),
                    });
                };
                let default_init = if self.optional(TokenType::Assign) {
                    let mut default_expr = self.parse_assignment_expression_allow_in()?;
                    if let Some(Binding::Ident(name)) = binding.as_ref() {
                        name_anonymous_function(&mut default_expr, name);
                    }
                    Some(Box::new(default_expr))
                } else {
                    None
                };
                elems.push(ArrayPatternElem {
                    binding,
                    default_init,
                    rest: false,
                });
                if !self.optional(TokenType::Comma) {
                    self.expect(TokenType::RightBracket)?;
                    break;
                }
            }
            let end_span = self.current().map(|t| t.span).unwrap_or(start_span);
            Ok((Binding::ArrayPattern(elems), start_span.merge(end_span)))
        } else {
            let (name, span) = self.expect_binding_identifier()?;
            Ok((Binding::Ident(name), span))
        }
    }

    fn parse_expression_statement(&mut self) -> Result<Statement, ParseError> {
        let first = self.current().map(|t| t.token_type.clone());
        let mut expr = self.parse_expression()?;
        self.end_statement()?;
        if let Expression::Literal(literal) = &expr
            && let LiteralValue::String(value) = &literal.value
        {
            let span = literal.span;
            let written = self.source.get(span.start.byte_offset as usize + 1..(span.end.byte_offset as usize).saturating_sub(1));
            // In parentheses it is no directive, and `use strict` counts only without escapes.
            if first == Some(TokenType::LeftParen) || (value == "use strict" && written != Some("use strict")) {
                let string = Box::new(expr);
                expr = Expression::Binary(BinaryExpr { id: self.next_id(), span, op: BinaryOp::Comma, left: string.clone(), right: string });
            }
        }
        Ok(Statement::Expression(ExpressionStmt {
            id: self.next_id(),
            span: expr.span(),
            expression: Box::new(expr),
        }))
    }

    fn parse_yield(&mut self) -> Result<Expression, ParseError> {
        let start_span = self.expect_span(TokenType::Yield)?;
        let next = self.current().map(|t| (t.token_type.clone(), self.line_break_before(self.pos)));
        let ends = match &next {
            None => true,
            Some((tt, broken)) => {
                *broken
                    || matches!(
                        tt,
                        TokenType::Semicolon
                            | TokenType::RightBrace
                            | TokenType::RightParen
                            | TokenType::RightBracket
                            | TokenType::Comma
                            | TokenType::Colon
                            | TokenType::In
                            | TokenType::Eof
                    )
            }
        };
        let (argument, delegate, span) = if ends {
            (None, false, start_span)
        } else {
            let delegate = self.optional(TokenType::Multiply);
            let arg = self.parse_expression_prec(1)?;
            let span = start_span.merge(arg.span());
            (Some(Box::new(arg)), delegate, span)
        };
        Ok(Expression::Yield(crate::frontend::ast::YieldExpr {
            id: self.next_id(),
            span,
            argument,
            delegate,
        }))
    }

    fn parse_expression(&mut self) -> Result<Expression, ParseError> {
        let mut expr = self.parse_expression_prec(0)?;
        // Assignments end the precedence loop early, so a comma after one
        // (`a = 1, b = 2`) is left for here.
        while self.optional(TokenType::Comma) {
            let right = self.parse_expression_prec(1)?;
            let span = expr.span().merge(right.span());
            expr = Expression::Binary(BinaryExpr {
                id: self.next_id(),
                span,
                op: BinaryOp::Comma,
                left: Box::new(expr),
                right: Box::new(right),
            });
        }
        Ok(expr)
    }

    /// The `=` and compound assignment operators.
    fn is_assignment_token(token: &TokenType) -> bool {
        matches!(
            token,
            TokenType::Assign
                | TokenType::PlusAssign
                | TokenType::MinusAssign
                | TokenType::MultiplyAssign
                | TokenType::DivideAssign
                | TokenType::ModuloAssign
                | TokenType::ExponentAssign
                | TokenType::LeftShiftAssign
                | TokenType::RightShiftAssign
                | TokenType::UnsignedRightShiftAssign
                | TokenType::BitwiseAndAssign
                | TokenType::BitwiseOrAssign
                | TokenType::BitwiseXorAssign
                | TokenType::LogicalAndAssign
                | TokenType::NullishAssign
        )
    }

    /// Early error: only identifiers and member expressions can be assigned to.
    fn check_assign_target(&self, target: &Expression, calls_allowed: bool) -> Result<(), ParseError> {
        self.check_simple_target(target, calls_allowed)
    }

    fn parse_computed_key(&mut self) -> Result<Expression, ParseError> {
        let no_in = std::mem::replace(&mut self.no_in, false);
        let key = self.parse_expression_prec(1);
        self.no_in = no_in;
        key
    }

    fn parse_expression_allow_in(&mut self) -> Result<Expression, ParseError> {
        let no_in = std::mem::replace(&mut self.no_in, false);
        let expr = self.parse_expression();
        self.no_in = no_in;
        expr
    }

    fn parse_assignment_expression_allow_in(&mut self) -> Result<Expression, ParseError> {
        let no_in = std::mem::replace(&mut self.no_in, false);
        let expr = self.parse_expression_prec(2);
        self.no_in = no_in;
        let mut expr = expr?;
        if self.optional(TokenType::In) {
            let in_right = self.parse_expression_prec(2)?;
            expr = match expr {
                Expression::Assign(assign) => {
                    let rhs_span = assign.right.span().merge(in_right.span());
                    let rhs_with_in = Expression::Binary(BinaryExpr {
                        id: self.next_id(),
                        span: rhs_span,
                        op: BinaryOp::In,
                        left: assign.right,
                        right: Box::new(in_right),
                    });
                    let assign_span = assign.left.span().merge(rhs_with_in.span());
                    Expression::Assign(AssignExpr {
                        id: self.next_id(),
                        span: assign_span,
                        left: assign.left,
                        right: Box::new(rhs_with_in),
                    })
                }
                other => {
                    let span = other.span().merge(in_right.span());
                    Expression::Binary(BinaryExpr {
                        id: self.next_id(),
                        span,
                        op: BinaryOp::In,
                        left: Box::new(other),
                        right: Box::new(in_right),
                    })
                }
            };
        }
        Ok(expr)
    }

    fn parse_expression_prec(&mut self, min_prec: u8) -> Result<Expression, ParseError> {
        let around = std::mem::take(&mut self.links);
        let read = if min_prec <= 2 { self.parse_assignment_cover(min_prec) } else { self.parse_operators(min_prec) };
        self.links = self.links.max(around);
        read
    }

    fn parse_operators(&mut self, min_prec: u8) -> Result<Expression, ParseError> {
        self.check_recursion()?;

        // `yield` is an AssignmentExpression of its own, never an operand.
        if min_prec <= 2
            && self.generator_depth > 0
            && matches!(self.current().map(|t| &t.token_type), Some(TokenType::Yield))
        {
            let result = self.parse_yield();
            self.end_recursion();
            return result;
        }

        let first = self.pos;
        let mut left = if min_prec <= 9 && !self.no_in && self.private_in_follows() {
            let name = self.expect_private_name()?;
            Expression::Literal(LiteralExpr {
                id: self.next_id(),
                span: name.span,
                value: LiteralValue::String(self.private_key(&name.lexeme)),
                legacy_octal: false,
            })
        } else {
            self.parse_unary()?
        };

        // Nothing but a comma continues an arrow function.
        let ended = self.is_bare_arrow(&left) && self.current().is_none_or(|t| t.token_type != TokenType::Comma);
        if min_prec <= 2
            && !ended
            && matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Question)
            )
        {
            self.advance();
            let no_in = std::mem::replace(&mut self.no_in, false);
            let then_expr = self.parse_expression_prec(1);
            self.no_in = no_in;
            let then_expr = then_expr?;
            self.expect(TokenType::Colon)?;
            let else_expr = self.parse_expression_prec(1)?;
            let span = left.span().merge(else_expr.span());
            left = Expression::Conditional(ConditionalExpr {
                id: self.next_id(),
                span,
                condition: Box::new(left),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
            });
        }

        loop {
            self.link()?;
            // An assignment binds looser than every operator, so inside an
            // operand it ends the operand: `a + b = 1` is `(a + b) = 1`.
            if ended || min_prec > 2 && self.current().is_some_and(|t| Self::is_assignment_token(&t.token_type)) {
                break;
            }
            let op = match self.current().map(|t| &t.token_type) {
                Some(TokenType::Comma) => BinaryOp::Comma,
                Some(TokenType::Plus) => BinaryOp::Add,
                Some(TokenType::Minus) => BinaryOp::Sub,
                Some(TokenType::Multiply) => BinaryOp::Mul,
                Some(TokenType::Divide) => BinaryOp::Div,
                Some(TokenType::Modulo) => BinaryOp::Mod,
                Some(TokenType::Exponent) => BinaryOp::Pow,
                Some(TokenType::Equal) => BinaryOp::Eq,
                Some(TokenType::NotEqual) => BinaryOp::NotEq,
                Some(TokenType::StrictEqual) => BinaryOp::StrictEq,
                Some(TokenType::StrictNotEqual) => BinaryOp::StrictNotEq,
                Some(TokenType::LessThan) => BinaryOp::Lt,
                Some(TokenType::LessEqual) => BinaryOp::Lte,
                Some(TokenType::GreaterThan) => BinaryOp::Gt,
                Some(TokenType::GreaterEqual) => BinaryOp::Gte,
                Some(TokenType::LogicalAnd) => BinaryOp::LogicalAnd,
                Some(TokenType::LogicalOr) => BinaryOp::LogicalOr,
                Some(TokenType::NullishCoalescing) => BinaryOp::NullishCoalescing,
                Some(TokenType::LeftShift) => BinaryOp::LeftShift,
                Some(TokenType::RightShift) => BinaryOp::RightShift,
                Some(TokenType::UnsignedRightShift) => BinaryOp::UnsignedRightShift,
                Some(TokenType::BitwiseAnd) => BinaryOp::BitwiseAnd,
                Some(TokenType::BitwiseOr) => BinaryOp::BitwiseOr,
                Some(TokenType::BitwiseXor) => BinaryOp::BitwiseXor,
                Some(TokenType::Instanceof) => BinaryOp::Instanceof,
                Some(TokenType::In) if !self.no_in => BinaryOp::In,
                Some(TokenType::Assign) => {
                    self.end_recursion();
                    let left_span = left.span();
                    if matches!(left, Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_)) {
                        self.assignment_pattern(&left)?;
                    } else {
                        self.check_assign_target(&left, true)?;
                    }
                    self.advance();
                    let mut right = self.parse_expression_prec(2)?;
                    if let Expression::Identifier(target) = &left
                        && !self.is_parenthesized(&left)
                    {
                        name_anonymous_function(&mut right, &target.name);
                    }
                    let span = left_span.merge(right.span());
                    return Ok(Expression::Assign(AssignExpr {
                        id: self.next_id(),
                        span,
                        left: Box::new(left),
                        right: Box::new(right),
                    }));
                }
                Some(TokenType::PlusAssign
                    | TokenType::ExponentAssign
                    | TokenType::MinusAssign
                    | TokenType::MultiplyAssign
                    | TokenType::DivideAssign
                    | TokenType::ModuloAssign
                    | TokenType::LeftShiftAssign
                    | TokenType::RightShiftAssign
                    | TokenType::BitwiseAndAssign
                    | TokenType::BitwiseXorAssign
                    | TokenType::BitwiseOrAssign
                    | TokenType::UnsignedRightShiftAssign,
                ) => {
                    let op = match self.current().map(|t| &t.token_type) {
                        Some(TokenType::PlusAssign) => BinaryOp::Add,
                        Some(TokenType::ExponentAssign) => BinaryOp::Pow,
                        Some(TokenType::MinusAssign) => BinaryOp::Sub,
                        Some(TokenType::MultiplyAssign) => BinaryOp::Mul,
                        Some(TokenType::DivideAssign) => BinaryOp::Div,
                        Some(TokenType::ModuloAssign) => BinaryOp::Mod,
                        Some(TokenType::LeftShiftAssign) => BinaryOp::LeftShift,
                        Some(TokenType::RightShiftAssign) => BinaryOp::RightShift,
                        Some(TokenType::BitwiseAndAssign) => BinaryOp::BitwiseAnd,
                        Some(TokenType::BitwiseXorAssign) => BinaryOp::BitwiseXor,
                        Some(TokenType::BitwiseOrAssign) => BinaryOp::BitwiseOr,
                        _ => BinaryOp::UnsignedRightShift,
                    };
                    self.end_recursion();
                    let left_span = left.span();
                    self.check_assign_target(&left, true)?;
                    self.advance();
                    let right = self.parse_expression_prec(2)?;
                    let span = left_span.merge(right.span());
                    let id = self.next_id();
                    let held = held_by(&left, id);
                    let right = Expression::Binary(BinaryExpr { id: self.next_id(), span, op, left: Box::new(held), right: Box::new(right) });
                    return Ok(Expression::Assign(AssignExpr { id, span, left: Box::new(left), right: Box::new(right) }));
                }
                Some(TokenType::LogicalOrAssign) => {
                    self.end_recursion();
                    let left_span = left.span();
                    self.check_assign_target(&left, false)?;
                    self.advance();
                    let mut right = self.parse_expression_prec(2)?;
                    if let Expression::Identifier(target) = &left
                        && !self.is_parenthesized(&left)
                    {
                        name_anonymous_function(&mut right, &target.name);
                    }
                    let span = left_span.merge(right.span());
                    return Ok(Expression::LogicalAssign(LogicalAssignExpr {
                        id: self.next_id(),
                        span,
                        op: LogicalAssignOp::Or,
                        left: Box::new(left),
                        right: Box::new(right),
                    }));
                }
                Some(TokenType::LogicalAndAssign) => {
                    self.end_recursion();
                    let left_span = left.span();
                    self.check_assign_target(&left, false)?;
                    self.advance();
                    let mut right = self.parse_expression_prec(2)?;
                    if let Expression::Identifier(target) = &left
                        && !self.is_parenthesized(&left)
                    {
                        name_anonymous_function(&mut right, &target.name);
                    }
                    let span = left_span.merge(right.span());
                    return Ok(Expression::LogicalAssign(LogicalAssignExpr {
                        id: self.next_id(),
                        span,
                        op: LogicalAssignOp::And,
                        left: Box::new(left),
                        right: Box::new(right),
                    }));
                }
                Some(TokenType::NullishAssign) => {
                    self.end_recursion();
                    let left_span = left.span();
                    self.check_assign_target(&left, false)?;
                    self.advance();
                    let mut right = self.parse_expression_prec(2)?;
                    if let Expression::Identifier(target) = &left
                        && !self.is_parenthesized(&left)
                    {
                        name_anonymous_function(&mut right, &target.name);
                    }
                    let span = left_span.merge(right.span());
                    return Ok(Expression::LogicalAssign(LogicalAssignExpr {
                        id: self.next_id(),
                        span,
                        op: LogicalAssignOp::Nullish,
                        left: Box::new(left),
                        right: Box::new(right),
                    }));
                }
                _ => break,
            };

            let prec = binary_op_precedence(op);

            if prec < min_prec {
                break;
            }

            let next_min = if matches!(op, BinaryOp::Pow) {
                prec
            } else {
                prec + 1
            };
            if self.operand_mixes(&left, op, first, self.pos) {
                return Err(self.operand_error(&left));
            }
            self.advance();
            let right_first = self.pos;
            let right = self.parse_expression_prec(next_min)?;
            if op != BinaryOp::Pow && self.operand_mixes(&right, op, right_first, self.pos) {
                return Err(self.operand_error(&right));
            }
            if op != BinaryOp::Comma && matches!(right, Expression::ArrowFunction(_)) && !self.parenthesized(right_first, self.pos) {
                return Err(self.operand_error(&right));
            }
            let left_span = left.span();
            let right_span = right.span();
            let span = left_span.merge(right_span);

            left = Expression::Binary(BinaryExpr {
                id: self.next_id(),
                span,
                op,
                left: Box::new(left),
                right: Box::new(right),
            });
        }

        if min_prec <= 2
            && matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Question)
            )
        {
            self.advance();
            let no_in = std::mem::replace(&mut self.no_in, false);
            let then_expr = self.parse_expression_prec(1);
            self.no_in = no_in;
            let then_expr = then_expr?;
            self.expect(TokenType::Colon)?;
            let else_expr = self.parse_expression_prec(1)?;
            let span = left.span().merge(else_expr.span());
            left = Expression::Conditional(ConditionalExpr {
                id: self.next_id(),
                span,
                condition: Box::new(left),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
            });
        }

        self.end_recursion();
        Ok(left)
    }

    /// A private name that is the left side of `in`: `#x in object`.
    fn private_in_follows(&self) -> bool {
        self.current().is_some_and(|t| t.token_type == TokenType::Hash)
            && self.tokens.get(self.pos + 1).is_some_and(|t| t.token_type == TokenType::Identifier || t.token_type.is_keyword())
            && self.tokens.get(self.pos + 2).is_some_and(|t| t.token_type == TokenType::In)
    }

    /// Whether the tokens `first..end` are one parenthesized expression.
    fn parenthesized(&self, first: usize, end: usize) -> bool {
        if end == 0 || end <= first + 1 || self.tokens.get(first).map(|t| &t.token_type) != Some(&TokenType::LeftParen) {
            return false;
        }
        let mut depth = 0usize;
        for index in first..end {
            match self.tokens.get(index).map(|t| &t.token_type) {
                Some(TokenType::LeftParen) => depth += 1,
                Some(TokenType::RightParen) => {
                    depth -= 1;
                    if depth == 0 {
                        return index + 1 == end;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// An operand that its operator cannot take unparenthesized: `??` beside `||` or `&&`,
    /// and a unary operator's operand as the base of `**`.
    fn operand_mixes(&self, operand: &Expression, op: BinaryOp, first: usize, end: usize) -> bool {
        let bad = match (op, operand) {
            (BinaryOp::NullishCoalescing, Expression::Binary(b)) => matches!(b.op, BinaryOp::LogicalOr | BinaryOp::LogicalAnd),
            (BinaryOp::LogicalOr | BinaryOp::LogicalAnd, Expression::Binary(b)) => b.op == BinaryOp::NullishCoalescing,
            (BinaryOp::Pow, Expression::Unary(_) | Expression::Await(_)) => true,
            _ => false,
        };
        bad && !self.parenthesized(first, end)
    }

    fn operand_error(&self, operand: &Expression) -> ParseError {
        ParseError {
            code: ErrorCode::ParseUnexpectedToken,
            message: "this operand needs parentheses beside this operator".to_string(),
            span: Some(operand.span()),
        }
    }

    /// Whether `e`, just read, is an arrow function without parentheses around it.
    fn is_bare_arrow(&self, e: &Expression) -> bool {
        matches!(e, Expression::ArrowFunction(arrow) if self.pos.checked_sub(1).and_then(|at| self.tokens.get(at)).is_some_and(|last| last.span.end == arrow.span.end))
    }

    fn parse_unary(&mut self) -> Result<Expression, ParseError> {
        self.check_recursion()?;

        let token = self.current().cloned();
        if let Some(ref t) = token {
            let (op, span) = match &t.token_type {
                TokenType::Increment => {
                    self.advance();
                    let argument = self.parse_unary()?;
                    self.check_assign_target(&argument, true)?;
                    let span = t.span.merge(argument.span());
                    self.end_recursion();
                    return Ok(Expression::PrefixIncrement(PostfixExpr {
                        id: self.next_id(),
                        span,
                        argument: Box::new(argument),
                    }));
                }
                TokenType::Decrement => {
                    self.advance();
                    let argument = self.parse_unary()?;
                    self.check_assign_target(&argument, true)?;
                    let span = t.span.merge(argument.span());
                    self.end_recursion();
                    return Ok(Expression::PrefixDecrement(PostfixExpr {
                        id: self.next_id(),
                        span,
                        argument: Box::new(argument),
                    }));
                }
                TokenType::Minus => {
                    self.advance();
                    (UnaryOp::Minus, t.span)
                }
                TokenType::Plus => {
                    self.advance();
                    (UnaryOp::Plus, t.span)
                }
                TokenType::LogicalNot => {
                    self.advance();
                    (UnaryOp::LogicalNot, t.span)
                }
                TokenType::BitwiseNot => {
                    self.advance();
                    (UnaryOp::BitwiseNot, t.span)
                }
                TokenType::Typeof => {
                    self.advance();
                    (UnaryOp::Typeof, t.span)
                }
                TokenType::Delete => {
                    self.advance();
                    (UnaryOp::Delete, t.span)
                }
                TokenType::Void => {
                    self.advance();
                    (UnaryOp::Void, t.span)
                }
                TokenType::New => {
                    let operand = self.parse_new_operand()?;
                    self.end_recursion();
                    return self.parse_postfix_continued(operand);
                }
                _ => {
                    self.end_recursion();
                    return self.parse_postfix();
                }
            };

            let arg = self.parse_unary()?;
            let full_span = span.merge(arg.span());
            self.end_recursion();
            return Ok(Expression::Unary(UnaryExpr {
                id: self.next_id(),
                span: full_span,
                op,
                argument: Box::new(arg),
            }));
        }

        self.end_recursion();
        self.parse_postfix()
    }

    /// `new` with its callee and arguments, before anything that follows it.
    fn parse_new_operand(&mut self) -> Result<Expression, ParseError> {
        self.check_recursion()?;
        let start_span = self.expect_span(TokenType::New)?;
        if matches!(self.current().map(|t| &t.token_type), Some(TokenType::Dot)) {
            self.advance();
            let target_token = self.expect_property_name()?;
            if target_token.lexeme != "target" || self.token_is_escaped(&target_token) {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedTokenInExpr,
                    message: "expected 'target' after new.".to_string(),
                    span: Some(target_token.span),
                });
            }
            let span = start_span.merge(target_token.span);
            let new_target = Expression::NewTarget(NewTargetExpr {
                id: self.next_id(),
                span,
            });
            self.end_recursion();
            return Ok(new_target);
        }
        if self.current().map(|t| &t.token_type) == Some(&TokenType::Import) {
            let after = self.tokens.get(self.pos + 2).map(|t| t.lexeme.as_str());
            if self.peek() == Some(&TokenType::LeftParen) || matches!(after, Some("defer" | "source")) {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedToken,
                    message: "an import call cannot be the callee of new".to_string(),
                    span: self.current().map(|t| t.span),
                });
            }
        }
        let mut callee = if self.current().is_some_and(|t| t.token_type == TokenType::New) { self.parse_new_operand()? } else { self.parse_primary()? };
        loop {
            if matches!(self.current().map(|t| &t.token_type), Some(TokenType::Dot)) {
                let start_span = callee.span();
                self.advance();
                let (name, name_span) = self.member_name()?;
                let span = start_span.merge(name_span);
                callee = Expression::Member(MemberExpr {
                    id: self.next_id(),
                    span,
                    object: Box::new(callee),
                    property: MemberProperty::Identifier(name),
                    optional: false,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::LeftBracket)
            ) {
                let start_span = callee.span();
                self.advance();
                let index = self.parse_expression_allow_in()?;
                let end_tok = self.expect(TokenType::RightBracket)?;
                let span = start_span.merge(end_tok.span);
                callee = Expression::Member(MemberExpr {
                    id: self.next_id(),
                    span,
                    object: Box::new(callee),
                    property: MemberProperty::Expression(Box::new(index)),
                    optional: false,
                });
            } else if let Some(template) = self.current().filter(|t| t.token_type == TokenType::TemplateLiteral).cloned() {
                self.advance();
                let args = self.tagged_template_args(&template.lexeme, template.span)?;
                let span = callee.span().merge(template.span);
                let call_id = self.next_id();
                self.mark_tagged(call_id);
                callee = Expression::Call(CallExpr { id: call_id, span, callee: Box::new(callee), args, optional: false });
            } else {
                break;
            }
        }
        let (args, span) = if matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::LeftParen)
        ) {
            self.advance();
            let args = self.parse_call_args()?;
            let end_tok = self.expect(TokenType::RightParen)?;
            (args, callee.span().merge(end_tok.span))
        } else {
            (Vec::new(), callee.span())
        };
        let new_expr = Expression::New(NewExpr {
            id: self.next_id(),
            span,
            callee: Box::new(callee),
            args,
        });
        self.end_recursion();
        Ok(new_expr)
    }

    /// The name after a `.`, private or not.
    fn member_name(&mut self) -> Result<(String, Span), ParseError> {
        if matches!(self.current().map(|t| &t.token_type), Some(TokenType::Hash)) {
            let name = self.expect_private_name()?;
            Ok((self.private_key(&name.lexeme), name.span))
        } else {
            let name = self.expect_property_name()?;
            Ok((name.lexeme.to_string(), name.span))
        }
    }

    fn parse_postfix(&mut self) -> Result<Expression, ParseError> {
        let expr = self.parse_primary()?;
        if self.is_bare_arrow(&expr) {
            return Ok(expr);
        }
        self.parse_postfix_continued(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, ParseError> {
        let mut args = Vec::new();
        while !matches!(
            self.current().map(|t| &t.token_type),
            Some(TokenType::RightParen) | Some(TokenType::Eof) | None
        ) {
            if self.optional(TokenType::Spread) {
                args.push(CallArg::Spread(self.parse_expression_prec(1)?));
            } else {
                args.push(CallArg::Expr(self.parse_expression_prec(1)?));
            }
            if !self.optional(TokenType::Comma) {
                break;
            }
        }
        Ok(args)
    }

    fn parse_postfix_continued(&mut self, mut expr: Expression) -> Result<Expression, ParseError> {
        loop {
            self.link()?;
            if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::OptionalChaining)
            ) && matches!(self.peek(), Some(TokenType::LeftParen))
            {
                self.advance();
                self.advance();
                let args = self.parse_call_args()?;
                let end_token = self.expect(TokenType::RightParen)?;
                let span = expr.span().merge(end_token.span);
                expr = Expression::Call(CallExpr { id: self.next_id(), span, callee: Box::new(expr), args, optional: true });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::LeftParen)
            ) {
                let start_span = expr.span();
                self.advance();
                let args = self.parse_call_args()?;
                let end_token = self.expect(TokenType::RightParen)?;
                let span = start_span.merge(end_token.span);
                if matches!(&expr, Expression::Identifier(id) if id.name == "eval") {
                    self.eval_calls += 1;
                }
                expr = Expression::Call(CallExpr {
                    id: self.next_id(),
                    span,
                    callee: Box::new(expr),
                    args,
                    optional: false,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::TemplateLiteral)
            ) {
                let template_token = self
                    .current()
                    .ok_or_else(|| ParseError {
                        code: ErrorCode::ParseUnexpectedEofInExpr,
                        message: "unexpected end of input in tagged template".to_string(),
                        span: None,
                    })?
                    .clone();
                let template_span = template_token.span;
                let raw = template_token.lexeme.to_string();
                if self.in_optional_chain(&expr) {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "a template cannot follow an optional chain".to_string(),
                        span: Some(template_span),
                    });
                }
                self.advance();
                let args = self.tagged_template_args(&raw, template_span)?;
                let span = expr.span().merge(template_span);
                let call_id = self.next_id();
                self.mark_tagged(call_id);
                expr = Expression::Call(CallExpr {
                    id: call_id,
                    span,
                    callee: Box::new(expr),
                    args,
                    optional: false,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::OptionalChaining)
            ) && matches!(self.peek(), Some(TokenType::LeftBracket))
            {
                let start_span = expr.span();
                self.advance();
                self.expect(TokenType::LeftBracket)?;
                let index = self.parse_expression_allow_in()?;
                let end_tok = self.expect(TokenType::RightBracket)?;
                let span = start_span.merge(end_tok.span);
                expr = Expression::Member(MemberExpr {
                    id: self.next_id(),
                    span,
                    object: Box::new(expr),
                    property: MemberProperty::Expression(Box::new(index)),
                    optional: true,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Dot) | Some(TokenType::OptionalChaining)
            ) {
                let optional = matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::OptionalChaining)
                );
                let start_span = expr.span();
                self.advance();
                let (prop, prop_span) = self.member_name()?;
                let span = start_span.merge(prop_span);
                expr = Expression::Member(MemberExpr {
                    id: self.next_id(),
                    span,
                    object: Box::new(expr),
                    property: MemberProperty::Identifier(prop),
                    optional,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::LeftBracket)
            ) {
                let start_span = expr.span();
                self.advance();
                let index = self.parse_expression_allow_in()?;
                let end_tok = self.expect(TokenType::RightBracket)?;
                let span = start_span.merge(end_tok.span);
                expr = Expression::Member(MemberExpr {
                    id: self.next_id(),
                    span,
                    object: Box::new(expr),
                    property: MemberProperty::Expression(Box::new(index)),
                    optional: false,
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Increment)
            ) && !self.line_break_before(self.pos)
            {
                let start_span = expr.span();
                self.check_assign_target(&expr, true)?;
                self.advance();
                let span = start_span.merge(self.current().map(|t| t.span).unwrap_or(start_span));
                expr = Expression::PostfixIncrement(PostfixExpr {
                    id: self.next_id(),
                    span,
                    argument: Box::new(expr),
                });
            } else if matches!(
                self.current().map(|t| &t.token_type),
                Some(TokenType::Decrement)
            ) && !self.line_break_before(self.pos)
            {
                let start_span = expr.span();
                self.check_assign_target(&expr, true)?;
                self.advance();
                let span = start_span.merge(self.current().map(|t| t.span).unwrap_or(start_span));
                expr = Expression::PostfixDecrement(PostfixExpr {
                    id: self.next_id(),
                    span,
                    argument: Box::new(expr),
                });
            } else {
                break;
            }
        }

        Ok(expr)
    }

    /// Called at a `/` that starts a regular expression. Re-lexes the regexp
    /// and resumes the old token stream at the first token boundary where the
    /// lexer's state matches, so only the regexp itself is scanned again.
    fn rescan_regex_at_current(&mut self) {
        let slash = self.tokens[self.pos].span.start;
        let (first, mut lexer) = Lexer::regex_at(self.source.clone(), slash);
        let mut fresh = vec![first];
        let synced = loop {
            let last = fresh.last().expect("fresh tokens are never empty");
            if last.token_type == TokenType::Eof {
                // Nothing resynchronised: the new prefix runs to the old end of input.
                break self.tokens.len().saturating_sub(1);
            }
            let end = last.span.end.byte_offset;
            let k = self.tokens.partition_point(|t| t.span.end.byte_offset < end);
            if let Some(old) = self.tokens.get(k)
                && old.span.end.byte_offset == end
                && std::mem::discriminant(&old.token_type) == std::mem::discriminant(&last.token_type)
            {
                break k;
            }
            let mut token = lexer.next_in_context();
            if token.token_type == TokenType::Of {
                token.token_type = TokenType::Identifier;
            }
            fresh.push(token);
        };
        self.tokens.replace(self.pos, synced, fresh);
        self.paren_matches = None;
    }

    fn parse_primary(&mut self) -> Result<Expression, ParseError> {
        if let Some(token) = self.current()
            && matches!(token.token_type, TokenType::Divide | TokenType::DivideAssign)
        {
            self.rescan_regex_at_current();
        }
        let token = self
            .current()
            .ok_or_else(|| ParseError {
                code: ErrorCode::ParseUnexpectedEofInExpr,
                message: "unexpected end of input in expression".to_string(),
                span: None,
            })?
            .clone();

        let (expr, _span) = match &token.token_type {
            TokenType::Number => {
                let span = token.span;
                self.advance();
                let val = numeric_literal(&token.lexeme);
                let legacy = token.lexeme.len() > 1 && token.lexeme.starts_with('0') && token.lexeme.as_bytes()[1].is_ascii_digit();
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: val,
                        legacy_octal: legacy,
                    }),
                    span,
                )
            }
            TokenType::BigInt => {
                let span = token.span;
                self.advance();
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: LiteralValue::BigInt(bigint_literal_decimal(&token.lexeme)),
                        legacy_octal: false,
                    }),
                    span,
                )
            }
            TokenType::String => {
                let span = token.span;
                self.advance();
                let s = token.lexeme;
                let raw = s
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| s.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                    .unwrap_or(&s);
                let legacy = has_legacy_octal_escape(raw);
                let s = process_string_escapes(raw);
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: LiteralValue::String(s),
                        legacy_octal: legacy,
                    }),
                    span,
                )
            }
            TokenType::True => {
                let span = token.span;
                self.advance();
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: LiteralValue::True,
                        legacy_octal: false,
                    }),
                    span,
                )
            }
            TokenType::False => {
                let span = token.span;
                self.advance();
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: LiteralValue::False,
                        legacy_octal: false,
                    }),
                    span,
                )
            }
            TokenType::Null => {
                let span = token.span;
                self.advance();
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: LiteralValue::Null,
                        legacy_octal: false,
                    }),
                    span,
                )
            }
            TokenType::RegExpLiteral(parts) => {
                let (pattern, flags) = (&parts.0, &parts.1);
                let span = token.span;
                // An invalid pattern is an early error, not a run-time throw.
                if let Err(message) = crate::runtime::regex::check(&lone::source_text(pattern), flags) {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message,
                        span: Some(span),
                    });
                }
                self.advance();
                let mut flags = flags.clone();
                if self.self_hosted {
                    flags.push(crate::runtime::builtins::INTERNAL_REGEXP_FLAG);
                }
                (
                    Expression::Literal(LiteralExpr {
                        id: self.next_id(),
                        span,
                        value: LiteralValue::RegExp {
                            pattern: pattern.clone(),
                            flags,
                        },
                        legacy_octal: false,
                    }),
                    span,
                )
            }
            TokenType::TemplateLiteral => {
                let span = token.span;
                let raw = token.lexeme.to_string();
                self.advance();
                let expr = self.parse_template_literal(&raw, span)?;
                (expr, span)
            }
            TokenType::This => {
                let span = token.span;
                self.advance();
                (
                    Expression::This(ThisExpr {
                        id: self.next_id(),
                        span,
                    }),
                    span,
                )
            }
            TokenType::Super => {
                let span = token.span;
                self.advance();
                (
                    Expression::Super(SuperExpr {
                        id: self.next_id(),
                        span,
                    }),
                    span,
                )
            }
            TokenType::Identifier => {
                let span = token.span;
                let name = token.lexeme.to_string();
                if self.escaped_reserved_word(&token) {
                    return Err(self.reserved_word_error(&token));
                }
                if (self.async_depth > 0 && name == "await") || (self.static_block && (name == "arguments" || name == "await" && !self.using.arrow_awaits)) {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: format!("'{name}' is reserved here"),
                        span: Some(span),
                    });
                }
                if self.generator_depth > 0 && name == "yield" {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "yield is reserved in generator functions".to_string(),
                        span: Some(span),
                    });
                }
                self.advance();
                if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::Arrow)
                ) {
                    if self.line_break_before(self.pos) {
                        return Err(ParseError { code: ErrorCode::ParseUnexpectedToken, message: "no line break before =>".to_string(), span: self.current().map(|t| t.span) });
                    }
                    self.advance();
                    let (arrow_expr, _) =
                        self.parse_arrow_body(span, vec![Param::Ident(name.clone())], false, false)?;
                    return Ok(arrow_expr);
                }
                (
                    Expression::Identifier(IdentifierExpr {
                        id: self.next_id(),
                        span,
                        name,
                    }),
                    span,
                )
            }
            TokenType::Yield | TokenType::Async | TokenType::Let
                if (token.token_type != TokenType::Yield || self.generator_depth == 0)
                    && self.peek() == Some(&TokenType::Arrow)
                    && !self.line_break_before(self.pos + 1) =>
            {
                self.advance();
                self.advance();
                let (arrow, _) = self.parse_arrow_body(token.span, vec![Param::Ident(token.lexeme.to_string())], false, false)?;
                return Ok(arrow);
            }
            TokenType::Yield => {
                let start_span = token.span;
                if self.generator_depth == 0 {
                    self.advance();
                    (
                        Expression::Identifier(IdentifierExpr {
                            id: self.next_id(),
                            span: start_span,
                            name: "yield".to_string(),
                        }),
                        start_span,
                    )
                } else {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "yield expression is not allowed here".to_string(),
                        span: Some(start_span),
                    });
                }
            }
            TokenType::Await => {
                if self.await_reserved_by_block() {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "'await' is reserved in a class static block".to_string(),
                        span: Some(token.span),
                    });
                }
                if self.async_depth == 0 {
                    let name = token.lexeme.to_string();
                    self.advance();
                    (
                        Expression::Identifier(IdentifierExpr {
                            id: self.next_id(),
                            span: token.span,
                            name,
                        }),
                        token.span,
                    )
                } else {
                    let start_span = token.span;
                    self.advance();
                    let arg = self.parse_unary()?;
                    let span = start_span.merge(arg.span());
                    (
                        Expression::Await(crate::frontend::ast::AwaitExpr {
                            id: self.next_id(),
                            span,
                            argument: Box::new(arg),
                        }),
                        span,
                    )
                }
            }
            TokenType::Let => {
                self.advance();
                (
                    Expression::Identifier(IdentifierExpr { id: self.next_id(), span: token.span, name: "let".to_string() }),
                    token.span,
                )
            }
            TokenType::Async => {
                let start_span = token.span;
                self.advance();
                if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::Function)
                ) && !self.line_break_before(self.pos) {
                    let fe = self.parse_function_expr_with_async(true)?;
                    let sp = fe.span;
                    (Expression::FunctionExpr(fe), sp)
                } else if matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::LeftParen)
                ) {
                    if let Some((arrow_expr, _span)) =
                        self.try_parse_async_arrow_function(start_span)?
                    {
                        return Ok(arrow_expr);
                    }
                    // A call of something named async.
                    (Expression::Identifier(IdentifierExpr { id: self.next_id(), span: start_span, name: "async".to_string() }), start_span)
                } else if !self.line_break_before(self.pos)
                    && match self.current().map(|t| &t.token_type) {
                        Some(TokenType::Identifier | TokenType::Async | TokenType::Yield | TokenType::Let) => self.peek() == Some(&TokenType::Arrow),
                        _ => false,
                    }
                {
                    self.async_depth += 1;
                    let name = self.expect_binding_identifier();
                    self.async_depth -= 1;
                    let name = name?.0;
                    self.expect(TokenType::Arrow)?;
                    self.async_depth += 1;
                    let arrow = self.parse_arrow_body(start_span, vec![Param::Ident(name)], true, false);
                    self.async_depth -= 1;
                    return Ok(arrow?.0);
                } else {
                    let span = start_span;
                    (
                        Expression::Identifier(IdentifierExpr {
                            id: self.next_id(),
                            span,
                            name: "async".to_string(),
                        }),
                        span,
                    )
                }
            }
            TokenType::LeftParen => {
                let start_span = token.span;
                if let Some((arrow_expr, _)) = self.try_parse_arrow_function()? {
                    return Ok(arrow_expr);
                }
                self.advance();
                let no_in = std::mem::replace(&mut self.no_in, false);
                let expr = self.parse_expression();
                self.no_in = no_in;
                let expr = expr?;
                self.mark_parenthesized(&expr);
                let end_tok = self.expect(TokenType::RightParen)?;
                let span = start_span.merge(end_tok.span);
                (expr, span)
            }
            TokenType::LeftBrace => {
                let start_span = token.span;
                self.advance();
                let mut properties = Vec::new();
                while !matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::RightBrace) | Some(TokenType::Eof) | None
                ) {
                    let property_start = self.current().map(|t| t.span).unwrap_or(start_span);
                    let property_token = self
                        .current()
                        .ok_or_else(|| ParseError {
                            code: ErrorCode::ParseUnexpectedEofExpected,
                            message: "unexpected end in object literal".to_string(),
                            span: None,
                        })?
                        .clone();

                    if property_token.token_type == TokenType::Spread {
                        self.advance();
                        let spread_expr = self.parse_assignment_expression_allow_in()?;
                        properties.push(ObjectPropertyOrSpread::Spread(spread_expr));
                        if !self.optional(TokenType::Comma) {
                            break;
                        }
                        self.mark_spread_comma(start_span);
                        continue;
                    }

                    let mut method_is_async = false;
                    let mut method_is_generator = false;
                    let async_prefix = self.current().is_some_and(|t| t.token_type == TokenType::Async)
                        && !self.line_break_before(self.pos + 1)
                        && !matches!(
                            self.peek(),
                            Some(TokenType::LeftParen)
                                | Some(TokenType::Colon)
                                | Some(TokenType::Comma)
                                | Some(TokenType::RightBrace)
                                | Some(TokenType::Eof)
                                | None
                        );
                    if async_prefix {
                        method_is_async = true;
                        self.advance();
                        method_is_generator = self.optional(TokenType::Multiply);
                    } else if self.optional(TokenType::Multiply) {
                        method_is_generator = true;
                    }

                    let property_token = self
                        .current()
                        .ok_or_else(|| ParseError {
                            code: ErrorCode::ParseUnexpectedEofExpected,
                            message: "unexpected end in object literal".to_string(),
                            span: None,
                        })?
                        .clone();

                    let is_accessor_prefix = !method_is_async
                        && !method_is_generator
                        && (self.is_modifier(&property_token, "get") || self.is_modifier(&property_token, "set"))
                        && !matches!(
                            self.peek(),
                            Some(TokenType::LeftParen)
                                | Some(TokenType::Colon)
                                | Some(TokenType::Comma)
                                | Some(TokenType::RightBrace)
                                | Some(TokenType::Eof)
                                | None
                        );

                    if is_accessor_prefix {
                        let accessor_kind = if property_token.lexeme == "get" {
                            ObjectPropertyKind::Get
                        } else {
                            ObjectPropertyKind::Set
                        };
                        self.advance();

                        let (key, key_span, method_name) = if matches!(
                            self.current().map(|t| &t.token_type),
                            Some(TokenType::LeftBracket)
                        ) {
                            let key_span = self.expect_span(TokenType::LeftBracket)?;
                            let computed_key = self.parse_computed_key()?;
                            self.expect(TokenType::RightBracket)?;
                            (ObjectPropertyKey::Computed(computed_key), key_span, None)
                        } else {
                            let (key, _is_identifier_key, key_span) =
                                self.parse_object_literal_static_key()?;
                            (ObjectPropertyKey::Static(key.clone()), key_span, Some(key))
                        };

                        let value = self.parse_object_method_expression(
                            property_start,
                            method_name,
                            false,
                            false,
                        )?;
                        properties.push(ObjectPropertyOrSpread::Property(ObjectProperty {
                            key,
                            value,
                            kind: accessor_kind,
                        }));
                    } else if property_token.token_type == TokenType::LeftBracket {
                        let key_span = property_token.span;
                        self.advance();
                        let computed_key = self.parse_computed_key()?;
                        self.expect(TokenType::RightBracket)?;

                        let value = if matches!(
                            self.current().map(|t| &t.token_type),
                            Some(TokenType::LeftParen)
                        ) {
                            self.parse_object_method_expression(
                                property_start,
                                None,
                                method_is_generator,
                                method_is_async,
                            )?
                        } else {
                            self.expect(TokenType::Colon)?;
                            self.cover_ok = true;
                            self.parse_assignment_expression_allow_in()?
                        };

                        properties.push(ObjectPropertyOrSpread::Property(ObjectProperty {
                            key: ObjectPropertyKey::Computed(computed_key),
                            value,
                            kind: ObjectPropertyKind::Data,
                        }));
                    } else {
                        let (key, is_identifier_key, key_span) =
                            self.parse_object_literal_static_key()?;
                        let is_identifier_key = is_identifier_key
                            || !method_is_async && !method_is_generator && match property_token.token_type {
                                TokenType::Yield => self.generator_depth == 0,
                                TokenType::Await => self.async_depth == 0 && !self.await_reserved_by_block(),
                                TokenType::Async | TokenType::Let => true,
                                _ => false,
                            };
                        let shorthand_ends = matches!(self.current().map(|t| &t.token_type), Some(TokenType::Comma | TokenType::RightBrace | TokenType::Assign));
                        if is_identifier_key && shorthand_ends && self.escaped_reserved_word(&property_token) {
                            return Err(self.reserved_word_error(&property_token));
                        }
                        if (method_is_generator || method_is_async) && self.current().map(|t| &t.token_type) != Some(&TokenType::LeftParen) {
                            return Err(ParseError {
                                code: ErrorCode::ParseUnexpectedToken,
                                message: "a generator or async property needs a method body".to_string(),
                                span: self.current().map(|t| t.span),
                            });
                        }

                        let mut shorthand = false;
                        let value = if matches!(
                            self.current().map(|t| &t.token_type),
                            Some(TokenType::LeftParen)
                        ) {
                            self.parse_object_method_expression(
                                property_start,
                                Some(key.clone()),
                                method_is_generator,
                                method_is_async,
                            )?
                        } else if self.optional(TokenType::Colon) {
                            self.cover_ok = true;
                            let mut value = self.parse_assignment_expression_allow_in()?;
                            name_anonymous_function(&mut value, &key);
                            value
                        } else if is_identifier_key && self.optional(TokenType::Assign) {
                            // Cover grammar for `{ key = default } = source`; only valid as
                            // a destructuring target, which is checked after the literal.
                            self.cover_init.get_or_insert(key_span);
                            let mut default_expr = self.parse_assignment_expression_allow_in()?;
                            name_anonymous_function(&mut default_expr, &key);
                            let target = Expression::Identifier(IdentifierExpr {
                                id: self.next_id(),
                                span: key_span,
                                name: key.clone(),
                            });
                            Expression::Assign(AssignExpr {
                                id: self.next_id(),
                                span: key_span.merge(default_expr.span()),
                                left: Box::new(target),
                                right: Box::new(default_expr),
                            })
                        } else if is_identifier_key {
                            shorthand = true;
                            Expression::Identifier(IdentifierExpr {
                                id: self.next_id(),
                                span: key_span,
                                name: key.clone(),
                            })
                        } else {
                            return Err(ParseError {
                                code: ErrorCode::ParseUnexpectedToken,
                                message: "unexpected token in object literal, expected Colon"
                                    .to_string(),
                                span: self.current().map(|t| t.span),
                            });
                        };

                        // A shorthand `__proto__` defines a property, as a computed key does.
                        let key = if shorthand && key == "__proto__" {
                            ObjectPropertyKey::Computed(Expression::Literal(LiteralExpr {
                                id: self.next_id(),
                                span: key_span,
                                value: LiteralValue::String(key),
                                legacy_octal: false,
                            }))
                        } else {
                            ObjectPropertyKey::Static(key)
                        };
                        properties.push(ObjectPropertyOrSpread::Property(ObjectProperty {
                            key,
                            value,
                            kind: ObjectPropertyKind::Data,
                        }));
                    }
                    if !self.optional(TokenType::Comma) {
                        break;
                    }
                }
                let end_tok = self.expect(TokenType::RightBrace)?;
                let span = start_span.merge(end_tok.span);
                (
                    Expression::ObjectLiteral(ObjectLiteralExpr {
                        id: self.next_id(),
                        span,
                        properties,
                    }),
                    span,
                )
            }
            TokenType::LeftBracket => {
                let start_span = token.span;
                self.advance();
                let mut elements = Vec::new();
                while !matches!(
                    self.current().map(|t| &t.token_type),
                    Some(TokenType::RightBracket) | Some(TokenType::Eof) | None
                ) {
                    if matches!(
                        self.current().map(|t| &t.token_type),
                        Some(TokenType::Comma)
                    ) {
                        elements.push(ArrayElement::Hole);
                        self.advance();
                    } else if self.optional(TokenType::Spread) {
                        elements.push(ArrayElement::Spread(self.parse_cover_element(1)?));
                        if !self.optional(TokenType::Comma) {
                            break;
                        }
                        self.mark_spread_comma(start_span);
                    } else {
                        elements.push(ArrayElement::Expr(self.parse_cover_element(1)?));
                        if !self.optional(TokenType::Comma) {
                            break;
                        }
                    }
                }
                let end_tok = self.expect(TokenType::RightBracket)?;
                let span = start_span.merge(end_tok.span);
                (
                    Expression::ArrayLiteral(ArrayLiteralExpr {
                        id: self.next_id(),
                        span,
                        elements,
                    }),
                    span,
                )
            }
            TokenType::Function => {
                let fe = self.parse_function_expr()?;
                let span = fe.span;
                (Expression::FunctionExpr(fe), span)
            }
            TokenType::Class => {
                let ce = self.parse_class_expr()?;
                let span = ce.span;
                (Expression::ClassExpr(ce), span)
            }
            TokenType::Import => {
                // `import.meta` reads the module's meta object (a parameter of
                // the module function); `import(x)` calls the host's loader.
                let start = token.span;
                self.advance();
                let mut callee_name = "__liora_dynamic_import";
                let mut dotted = false;
                let mut meta_expression = None;
                if self.optional(TokenType::Dot) {
                    let meta = self.expect(TokenType::Identifier)?;
                    match meta.lexeme.as_str() {
                        "meta" => {
                            if self.module_floor == 0 || self.token_is_escaped(&meta) {
                                return Err(ParseError {
                                    code: ErrorCode::ParseUnexpectedToken,
                                    message: "import.meta is only valid in module code".to_string(),
                                    span: Some(meta.span),
                                });
                            }
                            let span = Span::new(start.start, meta.span.end);
                            meta_expression = Some((Expression::Identifier(IdentifierExpr { id: self.next_id(), span, name: "__liora_meta".to_string() }), span));
                        }
                        "defer" => callee_name = "__liora_import_defer",
                        "source" => callee_name = "__liora_import_source",
                        _ => {
                            return Err(ParseError {
                                code: ErrorCode::ParseUnexpectedToken,
                                message: "the only import properties are meta, defer and source".to_string(),
                                span: Some(meta.span),
                            });
                        }
                    }
                    dotted = meta_expression.is_none();
                    if dotted && self.current().map(|t| &t.token_type) != Some(&TokenType::LeftParen) {
                        return Err(ParseError {
                            code: ErrorCode::ParseUnexpectedToken,
                            message: "a phase import must be called".to_string(),
                            span: self.current().map(|t| t.span),
                        });
                    }
                }
                if let Some(found) = meta_expression {
                    found
                } else if dotted || self.current().map(|t| &t.token_type) == Some(&TokenType::LeftParen) {
                    self.expect(TokenType::LeftParen)?;
                    let specifier = self.parse_assignment_expression_allow_in()?;
                    // The module's own meta object (`__liora_meta`) resolves the specifier.
                    let meta_id = self.next_id();
                    let mut args = vec![CallArg::Expr(specifier), CallArg::Expr(Expression::Identifier(IdentifierExpr { id: meta_id, span: start, name: "__liora_meta".to_string() }))];
                    if self.optional(TokenType::Comma) && self.current().map(|t| &t.token_type) != Some(&TokenType::RightParen) {
                        args.push(CallArg::Expr(self.parse_assignment_expression_allow_in()?));
                        self.optional(TokenType::Comma);
                    }
                    let end = self.expect(TokenType::RightParen)?.span;
                    let span = Span::new(start.start, end.end);
                    let callee = Expression::Identifier(IdentifierExpr { id: self.next_id(), span: start, name: callee_name.to_string() });
                    (Expression::Call(CallExpr { id: self.next_id(), span, callee: Box::new(callee), args, optional: false }), span)
                } else {
                    return Err(ParseError {
                        code: ErrorCode::ParseUnexpectedToken,
                        message: "import must be followed by . or (".to_string(),
                        span: Some(start),
                    });
                }
            }
            _ => {
                return Err(ParseError {
                    code: ErrorCode::ParseUnexpectedTokenInExpr,
                    message: format!("unexpected token in expression: {:?}", token.token_type),
                    span: Some(token.span),
                });
            }
        };

        Ok(expr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module_error(source: &str) -> bool {
        Parser::new_module(source).parse_module().is_err()
    }

    #[test]
    fn import_attributes_and_phases_parse_in_modules() {
        let mut parser = Parser::new_module("import a from 'x' with { type: 'json', 'k': 'v', };\nimport defer * as ns from 'y';\nimport source s from 'z';\nexport * from 'w' with { type: 'json' };");
        let module = parser.parse_module().expect("parses");
        let ModuleItem::Import(first) = &module.items[0] else { panic!() };
        assert_eq!(first.attributes, [("type".to_string(), "json".to_string()), ("k".to_string(), "v".to_string())]);
        let ModuleItem::Import(second) = &module.items[1] else { panic!() };
        assert_eq!(second.phase, ImportPhase::Defer);
        let ModuleItem::Import(third) = &module.items[2] else { panic!() };
        assert_eq!((third.phase, third.default.as_deref()), (ImportPhase::Source, Some("s")));
        assert_eq!(module.export_attributes, [("w".to_string(), vec![("type".to_string(), "json".to_string())])]);
        assert!(!module_error("import defer from 'x'; import source from 'y'; import source, { a } from 'z';"));
        assert!(module_error("import a from 'x' with { type: 'json', type: 'text' };"));
        assert!(module_error("import a from 'x' with { type: 1 };"));
        assert!(module_error("import defer { a } from 'x';"));
        assert!(module_error("export { a as '\\uD83D' };"));
    }

    #[test]
    fn import_calls_take_a_trailing_comma_and_cannot_be_constructed() {
        parse_ok("import(a); import(a,); import(a, b); import(a, b,); import.defer(a); import.source(a, b,);");
        for source in ["new import(a)", "new import.defer(a)", "import.defer", "import.source", "import.other(a)", "import()", "import(a, b, c)", "import(...a)"] {
            assert!(Parser::new(source).parse().is_err(), "{source}");
        }
    }

    #[test]
    fn import_meta_belongs_to_modules() {
        for source in ["import.meta;", "function f() { import.meta }", "import.m\\u0065ta;"] {
            assert!(Parser::new(source).parse().is_err(), "{source}");
        }
        assert!(Parser::new_module("new import.meta.x; function f() { import.meta }").parse_module().is_ok());
        assert!(module_error("import.meta = 1;"));
        assert!(module_error("import.meta++;"));
        for source in ["[import.meta] = [];", "({ a: import.meta } = {});", "[...import.meta] = [];", "for (import.meta in null) ;", "for (import.meta of []) ;", "import(a) = 1;"] {
            assert!(module_error(source), "{source}");
        }
        assert!(module_error("import.m\\u0065ta;"));
    }

    #[test]
    fn for_in_var_initializer_is_sloppy_only() {
        let accepts = |source: &str| crate::frontend::Parser::new(source).parse().is_ok_and(|script| crate::frontend::early_errors::check(&script).is_ok());
        assert!(accepts("for (var a = 0 in {}) ;"));
        assert!(accepts("for (var a = (1 in {}); ;) break;"));
        for source in ["'use strict'; for (var a = 0 in {}) ;", "for (var a = 0 of []) ;", "for (let a = 0 in {}) ;", "for (var [a] = 0 in {}) ;"] {
            assert!(!accepts(source), "{source}");
        }
    }

    #[test]
    fn heads_and_names_that_look_like_other_syntax() {
        parse_ok("async function f() { for await (async of []) ; } for (o = { get ['x' in e]() {} }; ;) break; let { 1n: a } = {}; o = { async m(a = super.x) {} };");
        assert!(Parser::new("async x;").parse().is_err());
        assert!(Parser::new("for (async of []) ;").parse().is_err());
        parse_ok("for (\\u0061sync of []) ;");
    }

    #[test]
    fn let_labels_a_statement_in_sloppy_code() {
        parse_ok("let: 1; let\nx = 2;");
        let accepts = |source: &str| crate::frontend::Parser::new(source).parse().is_ok_and(|script| crate::frontend::early_errors::check(&script).is_ok());
        assert!(!accepts("'use strict'; let: 1;"));
    }

    #[test]
    fn bigint_literals_are_property_names() {
        parse_ok("o = { 1n: 1, 0x10n() {} }; class C { 2n() {} static 3n = 1; get 4n() { return 1; } }");
    }

    #[test]
    fn get_before_generator_on_next_line_is_a_field() {
        let script = parse_ok("class A { get\n*a() {} }");
        let Statement::ClassDecl(class) = &script.body[0] else { panic!() };
        assert_eq!(class.body.members.len(), 2);
    }

    #[test]
    fn await_is_an_identifier_inside_arrows_of_static_blocks() {
        parse_ok("class C { static { (() => ({ await })); (() => { class await {} }); arguments: for (;;) { break arguments; } } }");
        assert!(Parser::new("class C { static { await: 1; } }").parse().is_err());
        assert!(Parser::new("class C { static { ({ await }); } }").parse().is_err());
    }

    #[test]
    fn reserved_words_cannot_be_spelled_with_escapes_as_identifiers() {
        for source in ["var v\\u0061r = 1;", "im\\u0070ort('x');", "x = n\\u0065w.target;", "v\\u0061r;"] {
            assert!(Parser::new(source).parse().is_err(), "{source}");
        }
        parse_ok("o = { v\\u0061r: 1 }; o.v\\u0061r; class await {}");
    }

    #[test]
    fn update_operators_need_a_reference_to_write() {
        for source in ["1++;", "++1;", "(a, b)--;", "'x'++;"] {
            assert!(Parser::new(source).parse().is_err(), "{source}");
        }
        parse_ok("a++; --a.b; c[0]++; (d)--;");
    }

    #[test]
    fn export_default_takes_a_function_or_class_declaration_or_an_expression() {
        let parsed = |source: &str| Parser::new_module(source).parse_module();
        assert!(parsed("export default function () {} if (true) {}").is_ok());
        assert!(parsed("export default class {} if (true) {}").is_ok());
        assert!(parsed("export default async function* () {}").is_ok());
        assert!(parsed("export default function () {}()").is_err());
        assert!(parsed("export default class {}()").is_err());
        assert!(parsed("export default (function () {})()").is_ok());
        assert!(parsed("export { 'a' as b }; var a;").is_err());
        assert!(parsed("export { 'a' as b } from 'x';").is_ok());
    }

    #[test]
    fn html_comments_are_comments_in_scripts_but_not_in_modules() {
        parse_ok("x = 1; <!-- a comment\n");
        assert!(module_error("x = 1; <!-- a comment\n"));
        assert!(module_error("/**/ --> a comment\n"));
    }

    #[test]
    fn invalid_assignment_targets_are_early_errors() {
        for source in ["this = 1;", "1 = 2;", "(a + b) += 1;", "'s' = 1;", "a + b = 1;", "a || b = 1;", "-a = 1;", "import('') = 1;", "import(a) += 1;"] {
            let err = Parser::new(source).parse().err().expect(source);
            assert_eq!(err.code, ErrorCode::EarlyInvalidAssignmentTarget, "{source}");
        }
        parse_ok("a.b = 1; [a, b] = c; ({a} = c); a ||= 1; x ? y : z = 1; a = b = c; a, b = 1;");
    }

    #[test]
    fn class_fields_on_one_line_need_a_semicolon() {
        for source in ["class A { a b }", "class A { a m() {} }", "class A { a = 1 b }"] {
            assert!(Parser::new(source).parse().is_err(), "{source}");
        }
        parse_ok("class A { a; b = 1; c\n d = 2\n static e } class B { a = 1; m() {} get\n x() {} }");
    }

    #[test]
    fn class_elements_take_unescaped_modifiers_and_adjacent_private_names() {
        for source in [
            "class C { # x; }", "class C { #x; m() { this.# x; } }", "class C { \\u0023x; }", "class C { m() { this.\\u0023x; } }",
            "class C { st\\u0061tic m() {} }", "class C { static g\\u0065t m() {} }", "class C { a\\u0073ync m() {} }",
            "class C { \\u200D_a; }", "class C extends () => {} {}", "class C extends a++ {}", "class C extends a ? b : c {}",
            "({ \\u0067et a() {} });", "({ \\u0061sync m() {} });", "({ async\n m() {} });",
        ] {
            assert!(Parser::new(source).parse().is_err(), "{source}");
        }
        for source in [
            "class C { #x; m() { this.#x; } }", "class C { static async *m() {} get a() {} set a(v) {} }", "class C { st\\u0061tic() {} }",
            "class C { async\n m() {} }", "class C extends (() => {}) {}", "class C extends a.b(c) {}", "class C extends class {} {}",
            "class C { \\u0061 = 1; #\\u0062; }", "var \\u{61}b\\u200D = 1;",
        ] {
            assert!(Parser::new(source).parse().is_ok(), "{source}");
        }
    }

    #[test]
    fn a_hashbang_is_a_comment_only_at_the_very_start_and_enum_is_reserved() {
        assert!(Parser::new("#! x\nvar a = 1;").parse().is_ok());
        for source in ["\n#! x\n", " #! x\n", "// c\n#! x\n", "\\u0023!x\n", "var enum = 1;", "enum => 1;", "x = enum;"] {
            let rejected = Parser::new(source).parse().map_or(true, |s| crate::frontend::check_early_errors(&s).is_err());
            assert!(rejected, "{source}");
        }
    }

    #[test]
    fn let_names_a_sloppy_parameter_and_function_expression() {
        for source in ["function f(let) {}", "(function let() {})", "(let) => 1;", "function f(a, let = 1) {}", "async function f() { (await a) ** 2; }"] {
            assert!(Parser::new(source).parse().is_ok_and(|s| crate::frontend::check_early_errors(&s).is_ok()), "{source}");
        }
        for source in ["'use strict'; function f(let) {}", "function f(let) { 'use strict'; }"] {
            assert!(Parser::new(source).parse().map_or(true, |s| crate::frontend::check_early_errors(&s).is_err()), "{source}");
        }
    }

    #[test]
    fn operators_and_function_forms_reject_what_the_grammar_forbids() {
        let rejected = |source: &str| Parser::new(source).parse().map_or(true, |s| crate::frontend::check_early_errors(&s).is_err());
        for source in [
            "a ?? b || c;", "a || b ?? c;", "a && b ?? c;", "-x ** 2;", "typeof x ** 2;", "\"use strict\"; eval ||= 1;", "\"use strict\"; arguments ??= 1;",
            "({ bre\\u0061k }) => 0;", "if (1) l: function f() {}", "new.target;", "function f() { new.\\u0074arget; }", "function* g() { var yield; }",
            "(function* (yield) {});", "(function* yield() {});", "function* g(a = yield) {}", "({ m(a, a) {} });", "({ get a(v) {} });",
            "({ set a() {} });", "({ __proto__: 1, __proto__: 2 });", "class C { get a(v) {} }", "class C { set a() {} }",
            "async function f() { await a ** 2; }", "enum: 1;", "async aw\\u0061it => 1;",
        ] {
            assert!(rejected(source), "{source}");
        }
        for source in [
            "(a || b) ?? c;", "a ?? (b && c);", "(-x) ** 2;", "2 ** -x;", "(function yield() {});", "function f() { new.target; }", "() => { function f() { new.target; } }",
            "({ set a(v = 1) {} });", "({ __proto__: a, __proto__: b } = x);", "({ __proto__: 1, ['__proto__']: 2, __proto__() {} });", "class C { x = new.target; }",
        ] {
            assert!(!rejected(source), "{source}");
        }
    }

    #[test]
    fn yield_await_and_arguments_follow_the_function_around_them() {
        let rejected = |source: &str| Parser::new(source).parse().map_or(true, |s| crate::frontend::check_early_errors(&s).is_err());
        for source in [
            "function* g() { var yield; }", "async function f() { var await; }", "class C { static { await; } }", "class C { static { var await; } }",
            "class C { static { arguments; } }", "class C { static { ({ await }); } }", "class C { static { (class await {}); } }",
            "function* g() { (a = yield) => 1; }", "async function f() { function g(a = await 1) {} }",
        ] {
            assert!(rejected(source), "{source}");
        }
        for source in [
            "function* g() { function h() { var yield = 1; yield = 2; } }", "async function f() { function g() { var await = 1; await = 2; } }",
            "class C { static { function f() { var await; arguments; } } }", "class C { static { (() => 1); ({ await: 1 }); } }",
            "function* g() { (function yield() {}); }", "async function f() { (function await() {}); }",
        ] {
            assert!(!rejected(source), "{source}");
        }
    }

    #[test]
    fn let_debugger_new_and_private_in_are_read_as_the_grammar_says() {
        let rejected = |source: &str| Parser::new(source).parse().map_or(true, |s| crate::frontend::check_early_errors(&s).is_err());
        for source in [
            "if (1) let x;", "\"use strict\"; var let;", "let let = 1;", "for (let of x);", "class C { #a; m() { #a in () => {}; } }",
            "class C { m() { #a in x; } }", "class C { #a; m() { 1 + #a in x; } }", "1 + () => {};", "class C { #a; m() { #a; } }",
        ] {
            assert!(rejected(source), "{source}");
        }
        for source in [
            "while (false) debugger;", "debugger;", "new new X().y();", "var let = 1; ({ let });", "for (let in {}) {}", "if (false) let\n{}",
            "class C { #a; m(o) { return #a in o; } }", "class C { #a; m(o) { return 1 + (#a in o); } }", "function await() {} function* yield() {}",
            "x = 1 + (() => 1);",
        ] {
            assert!(!rejected(source), "{source}");
        }
    }

    #[test]
    fn arrows_templates_for_of_and_switch_follow_their_grammar() {
        let rejected = |source: &str| Parser::new(source).parse().map_or(true, |s| crate::frontend::check_early_errors(&s).is_err());
        for source in [
            "var f = x\n=> 1;", "var f = ()\n=> 1;", "async\n(x) => 1;", "async (x = await) => 1;", "a?.b`t`;", "a?.[0]`t`;",
            "for (x of [], []) ;", "for (var x o\\u0066 []) ;", "({ * f });", "switch (1) { default: break; default: break; }",
        ] {
            assert!(rejected(source), "{source}");
        }
        for source in [
            "var f = x => 1;", "var f = (\n) => 1;", "async (x) => await x;", "(a?.b)`t`;", "for (x of y) ;", "for (x in y, z) ;", "({ *f() {}, async g() {} });",
            "switch (1) { default: break; case 1: break; }",
        ] {
            assert!(!rejected(source), "{source}");
        }
    }

    #[test]
    fn call_targets_are_early_errors_only_in_strict_code() {
        let strict_error = |source: &str| {
            let script = Parser::new(source).parse().unwrap();
            crate::frontend::check_early_errors(&script).err().is_some()
        };
        assert!(!strict_error("f() = 1;"));
        assert!(strict_error("'use strict'; f() = 1;"));
        assert!(strict_error("'use strict'; f()++;"));
        assert!(Parser::new("f() ||= 1;").parse().is_err());
        assert_eq!(crate::driver::Driver::run("function main() { try { (function () { f() = 1; })(); } catch (e) { return e instanceof ReferenceError ? 1 : 0; } function f() {} return 0; }").unwrap(), 1);
    }
    #[test]
    fn arrow_parameters_use_the_formal_binding_grammar() {
        for source in [
            "const filter = ({device:e}) => e.ready ? 'allow' : 'block';",
            "const f = ({a = 1} = {}, [b] = [], ...rest) => a;",
            "const f = async ({device:e}) => e.ready;",
            "const f = async ([a, b]) => a;",
            "({device: 1}); ([1, 2]); (a + b);",
        ] { parse_ok(source); }
        assert_eq!(crate::driver::Driver::run(
            "function main() { var f = ({device:e}) => e.ready ? 7 : 9; return f({device: {ready: true}}); }"
        ).unwrap(), 7);
    }

    #[test]
    fn regexp_goal_after_statements_keeps_expression_division() {
        for source in [
            "if (ok) {} /a/.test(text);",
            "if (ok) /a/.test(text);",
            "while (ok) /a/.test(text);",
            "function f() {} /a/.test(text);",
            "if (ok) {} /[\"'/*]/.test(text); var of = 1;",
            "if (ok) {} /=/.test(text);",
            "var value = ({n: 12}).n / 3;",
            "var value = function() {} / 2;",
            "for (var value of /a/.source) {}",
        ] { parse_ok(source); }
        assert_eq!(crate::driver::Driver::run(
            "function main() { if (true) {} /a/.test('a'); return 42 / 2; }"
        ).unwrap(), 21);
    }

    #[test]
    fn object_rest_in_patterns_takes_the_remaining_own_properties() {
        for source in [
            "var {a, ...r} = {a: 1};",
            "function f({k, ...rest}) { return rest; }",
            "var g = ({p, ...s}) => s;",
            "var t, r; ({b: t, ...r} = {b: 1});",
            "var {...all} = {u: 1};",
        ] { parse_ok(source); }
        assert_eq!(crate::driver::Driver::run(
            "function main() { var {a, ...r} = {a: 1, b: 2, c: 3}; var {x = 9, ...q} = {x: undefined, y: 5}; var g = ({p, ...s}) => s.z; return (a === 1 && Object.keys(r).join() === 'b,c' ? 1 : 0) + (x === 9 && q.y === 5 && !('x' in q) ? 10 : 0) + g({p: 0, z: 7}); }"
        ).unwrap(), 18);
    }

    #[test]
    fn async_identifier_arrow_awaits_and_array_for_of_patterns_parse() {
        for source in [
            "var f = async e => { return await e; };",
            "var f = async e => { return {r: await e}; };",
            "var a, b; for ([a, b] of [[1, 2]]) {}",
        ] { parse_ok(source); }
        assert_eq!(crate::driver::Driver::run(
            "function main() { var o, a, s = 0; for ([o, a] of [[1, 2], [3, 4]]) s += o * 10 + a; return s; }"
        ).unwrap(), 46);
    }

    #[test]
    fn invalid_identifier_escape_is_a_parse_error_not_a_loop() {
        for source in [r"var \u{00_76} = 1;", r"var a\u{_};", r"var \u{110000} = 1;"] {
            let mut parser = Parser::new(source);
            assert!(parser.parse().is_err(), "{source}");
        }
    }

    #[test]
    fn optional_call_parses_and_calls_only_when_present() {
        for source in [
            "d?.(1);",
            "this.t?.(e);",
            "a.b?.(c, ...d);",
            "f?.(x)?.y;",
        ] { parse_ok(source); }
        assert_eq!(crate::driver::Driver::run(
            "function main() { var f = null, g = function (x) { return x + 1; }; return (f?.(1) === undefined ? 10 : 0) + g?.(2); }"
        ).unwrap(), 13);
    }

    #[test]
    fn of_is_an_identifier_outside_for_of_separator() {
        for source in [
            "var of = 1; of += 2; of / 3;",
            "function of(of) { return {of}; } of(3);",
            "let of = (of) => of;",
            "of: { break of; }",
            "for (var of of [1, 2]) {}",
            "for (of of [1, 2]) {}",
            "for (let of = 0; of < 2; of++) {}",
        ] { parse_ok(source); }
        assert_eq!(crate::driver::Driver::run(
            "function main() { var of = 0; for (of of [2, 3]) {} return of; }"
        ).unwrap(), 3);
    }

    fn parse_ok(source: &str) -> Script {
        let mut parser = Parser::new(source);
        parser.parse().expect(&format!("parse failed: {}", source))
    }

    fn parse_err(source: &str) -> ParseError {
        let mut parser = Parser::new(source);
        parser
            .parse()
            .map(|_| panic!("expected parse error"))
            .unwrap_err()
    }

    #[test]
    fn parse_function_return() {
        let script = parse_ok("function main() { return 50; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                assert_eq!(
                    b.body.len(),
                    1,
                    "block should have 1 stmt, got {:?}",
                    b.body
                );
                if let Statement::Return(r) = &b.body[0] {
                    assert!(r.argument.is_some(), "return should have argument");
                }
            }
        }
    }

    #[test]
    fn parse_empty_block() {
        let script = parse_ok("function f() {}");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_default_source() {
        let script = parse_ok("function main() { return 50; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                assert_eq!(
                    b.body.len(),
                    1,
                    "block body len={} {:?}",
                    b.body.len(),
                    b.body
                );
            }
        }
    }

    #[test]
    fn parse_function_no_params() {
        let script = parse_ok("function foo() { return 1; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            assert_eq!(f.name, "foo");
            assert!(f.params.is_empty());
        }
    }

    #[test]
    fn parse_function_default_param() {
        let script = parse_ok("function f(x, y = 10) { return x + y; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            assert_eq!(f.params.len(), 2);
            assert!(matches!(&f.params[0], crate::frontend::ast::Param::Ident(n) if n == "x"));
            assert!(matches!(&f.params[1], crate::frontend::ast::Param::Default(n, _) if n == "y"));
        }
    }

    #[test]
    fn parse_comma_after_assignment() {
        let script = parse_ok("function f() { var a, b; (a = 1, b = 2); a = 3, b = 4; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_rest_param() {
        let script = parse_ok("function f(a, b, ...rest) { return rest.length; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            assert_eq!(f.params.len(), 3);
            assert!(matches!(&f.params[0], crate::frontend::ast::Param::Ident(n) if n == "a"));
            assert!(matches!(&f.params[1], crate::frontend::ast::Param::Ident(n) if n == "b"));
            assert!(matches!(&f.params[2], crate::frontend::ast::Param::Rest(n) if n == "rest"));
        }
    }

    #[test]
    fn parse_arrow_single_param() {
        let script = parse_ok("function f() { var g = x => x + 1; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_arrow_multi_param() {
        let script = parse_ok("function f() { var g = (a, b) => a + b; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_arrow_no_param() {
        let script = parse_ok("function f() { var g = () => 42; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_arrow_block_body() {
        let script = parse_ok("function f() { var g = (x) => { return x * 2; }; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn throw_cannot_take_its_operand_on_the_next_line() {
        parse_err("throw\n1");
    }

    #[test]
    fn return_ends_at_a_line_break() {
        let script = parse_ok("function f() { return\n1; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Return(r) = &b.body[0] {
                    assert!(r.argument.is_none());
                    return;
                }
            }
        }
        panic!("return statement expected");
    }

    #[test]
    fn parse_return_no_arg() {
        let script = parse_ok("function f() { return; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Return(r) = &b.body[0] {
                    assert!(r.argument.is_none());
                }
            }
        }
    }

    #[test]
    fn parse_return_no_semicolon() {
        let script = parse_ok("function f() { return 1 }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_int() {
        let script = parse_ok("function f() { return 42; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_float() {
        let script = parse_ok("function f() { return 3.14; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_string_double() {
        let script = parse_ok(r#"function f() { return "hello"; }"#);
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_string_single() {
        let script = parse_ok("function f() { return 'world'; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_true() {
        let script = parse_ok("function f() { return true; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_false() {
        let script = parse_ok("function f() { return false; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_literal_null() {
        let script = parse_ok("function f() { return null; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_binary_add() {
        let script = parse_ok("function f() { return 1 + 2; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_postfix_increment() {
        let script = parse_ok("function f() { var x = 0; return x++; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = f.body.as_ref() {
                if let Statement::Return(r) = &b.body[1] {
                    let arg = r.argument.as_ref().unwrap();
                    assert!(matches!(arg.as_ref(), Expression::PostfixIncrement(_)));
                }
            }
        }
    }

    #[test]
    fn parse_prefix_increment() {
        let script = parse_ok("function f() { var x = 0; return ++x; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = f.body.as_ref() {
                if let Statement::Return(r) = &b.body[1] {
                    let arg = r.argument.as_ref().unwrap();
                    assert!(matches!(arg.as_ref(), Expression::PrefixIncrement(_)));
                }
            }
        }
    }

    #[test]
    fn parse_prefix_decrement() {
        let script = parse_ok("function f() { var x = 1; return --x; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = f.body.as_ref() {
                if let Statement::Return(r) = &b.body[1] {
                    let arg = r.argument.as_ref().unwrap();
                    assert!(matches!(arg.as_ref(), Expression::PrefixDecrement(_)));
                }
            }
        }
    }

    #[test]
    fn parse_plus_assign() {
        let script = parse_ok("function f() { var x = 0; x += 1; return x; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = f.body.as_ref() {
                if let Statement::Expression(e) = &b.body[1] {
                    if let Expression::Assign(a) = e.expression.as_ref() {
                        assert!(
                            matches!(a.right.as_ref(), Expression::Binary(bin) if bin.op == BinaryOp::Add)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn parse_binary_sub() {
        let script = parse_ok("function f() { return 5 - 3; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_unary_minus() {
        let script = parse_ok("function f() { return -5; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_unary_plus() {
        let script = parse_ok("function f() { return +5; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_unary_not() {
        let script = parse_ok("function f() { return !true; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_call_one_arg() {
        let script = parse_ok("function f() { return foo(1); }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_if_then() {
        let script = parse_ok("function f() { if (true) return 1; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_if_else() {
        let script = parse_ok("function f() { if (x) return 1; else return 2; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_if_block() {
        let script = parse_ok("function f() { if (x) { return 1; } }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_while() {
        let script = parse_ok("function f() { while (x) return 1; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_while_block() {
        let script = parse_ok("function f() { while (x) { return 1; } }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_var_decl() {
        let script = parse_ok("function f() { var x; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_var_decl_init() {
        let script = parse_ok("function f() { var x = 1; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_var_decl_multi() {
        let script = parse_ok("function f() { var a, b, c; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_let_decl() {
        let script = parse_ok("function f() { let x; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_let_decl_init() {
        let script = parse_ok("function f() { let x = 1; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_const_decl() {
        let script = parse_ok("function f() { const x = 1; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_const_decl_multi() {
        let script = parse_ok("function f() { const a = 1, b = 2; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_block_nested() {
        let script = parse_ok("function f() { { { return 1; } } }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_expr_stmt() {
        let script = parse_ok("function f() { 1 + 2; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_expr_stmt_no_semicolon() {
        let script = parse_ok("function f() { 1 + 2 }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_multi_stmt() {
        let script = parse_ok("function f() { var x = 1; return x; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_multi_stmt_block() {
        let script = parse_ok("function f() { { var x = 1; return x; } }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_nested_blocks() {
        let script = parse_ok("function f() { { { return 42; } } }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_identifier() {
        let script = parse_ok("function f() { return x; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_this() {
        let script = parse_ok("function main() { return this; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Return(r) = &b.body[0] {
                    assert!(matches!(
                        r.argument.as_ref().map(|e| e.as_ref()),
                        Some(Expression::This(_))
                    ));
                }
            }
        }
    }

    #[test]
    fn parse_script_empty() {
        let script = parse_ok("");
        assert!(script.body.is_empty());
    }

    #[test]
    fn parse_script_mixed() {
        let script = parse_ok("var x = 1; function f() { return x; }");
        assert_eq!(script.body.len(), 2);
    }

    #[test]
    fn parse_var_top_level() {
        let script = parse_ok("var x = 1;");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_let_top_level() {
        let script = parse_ok("let x = 1;");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_const_top_level() {
        let script = parse_ok("const x = 1;");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_if_top_level() {
        let script = parse_ok("if (true) return 1;");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_while_top_level() {
        let script = parse_ok("while (false) {}");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_break_in_while() {
        let script = parse_ok("while (true) { break; }");
        if let Statement::While(w) = &script.body[0] {
            if let Statement::Block(b) = &*w.body {
                if let Statement::Break(br) = &b.body[0] {
                    assert!(br.label.is_none());
                } else {
                    panic!("expected Break");
                }
            }
        }
    }

    #[test]
    fn parse_continue_in_for() {
        let script = parse_ok("for (;;) { continue; }");
        if let Statement::For(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Continue(c) = &b.body[0] {
                    assert!(c.label.is_none());
                } else {
                    panic!("expected Continue");
                }
            }
        }
    }

    #[test]
    fn parse_break_with_label() {
        let script = parse_ok("while (true) { break loop; }");
        if let Statement::While(w) = &script.body[0] {
            if let Statement::Block(b) = &*w.body {
                if let Statement::Break(br) = &b.body[0] {
                    assert_eq!(br.label.as_deref(), Some("loop"));
                } else {
                    panic!("expected Break with label");
                }
            }
        }
    }

    #[test]
    fn parse_function_expr() {
        let script = parse_ok("function main() { return (function () { return 42; })(); }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Return(r) = &b.body[0] {
                    let arg = r.argument.as_ref().expect("return has arg");
                    if let Expression::Call(c) = arg.as_ref() {
                        if let Expression::FunctionExpr(fe) = c.callee.as_ref() {
                            assert!(fe.name.is_none(), "anonymous function expr");
                            assert_eq!(fe.params.len(), 0);
                            return;
                        }
                    }
                }
            }
        }
        panic!("expected IIFE with function expr");
    }

    #[test]
    fn parse_class_expr() {
        let script = parse_ok("function f() { return class Foo { }; }");
        assert_eq!(script.body.len(), 1);
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Return(r) = &b.body[0] {
                    let arg = r.argument.as_ref().expect("return has arg");
                    if let Expression::ClassExpr(ce) = arg.as_ref() {
                        assert_eq!(ce.name.as_deref(), Some("Foo"));
                        return;
                    }
                }
            }
        }
        panic!("expected class expr in return");
    }

    #[test]
    fn parse_class_decl() {
        let script = parse_ok("class Bar { }");
        assert_eq!(script.body.len(), 1);
        if let Statement::ClassDecl(c) = &script.body[0] {
            assert_eq!(c.name, "Bar");
            return;
        }
        panic!("expected class decl");
    }

    #[test]
    fn parse_number_scientific() {
        let script = parse_ok("function f() { return 1e10; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_number_negative() {
        let script = parse_ok("function f() { return -42; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_double_negation() {
        let script = parse_ok("function f() { return !!x; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_var_decl_no_init() {
        let script = parse_ok("function f() { var a, b, c = 3; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_let_decl_multi() {
        let script = parse_ok("function f() { let a = 1, b = 2; }");
        assert_eq!(script.body.len(), 1);
    }

    #[test]
    fn parse_error_unexpected_eof() {
        let err = parse_err("function 123");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_token() {
        let err = parse_err("function 123 () {}");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_rparen() {
        let err = parse_err("function f( ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_rbrace() {
        let err = parse_err("function f() { return 1 ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_expr_unexpected() {
        let err = parse_err("function f() { return + ; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_empty_function_name() {
        let err = parse_err("function () {}");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_semicolon_for() {
        let err = parse_err("function f() { for (i = 0 i < 10;) {} }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_const_requires_init() {
        let err = parse_err("function f() { const ; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_const_automatic_semicolon_insertion() {
        assert!(Parser::new("function f() { const x = 1 }").parse().is_ok());
        let err = parse_err("function f() { const x = 1 const y = 2; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_empty_input_expr() {
        let err = parse_err("function f() { return ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_in_primary() {
        let err = parse_err("function f() { ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_rparen_expr() {
        let err = parse_err("function f() { return (1 + 2; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_rparen_while() {
        let err = parse_err("function f() { while (x return 1; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_rparen_for() {
        let err = parse_err("function f() { for (;; return 1; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_lbrace_block() {
        let err = parse_err("function f( ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_var_decl_no_name() {
        let err = parse_err("function f() { var ; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_let_decl_no_name() {
        let err = parse_err("function f() { let x = ; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_for_missing_semicolons() {
        let err = parse_err("function f() { for (i) {} }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_if_missing_condition() {
        let err = parse_err("function f() { if () return 1; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_while_missing_condition() {
        let err = parse_err("function f() { while () return 1; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_call_missing_rparen() {
        let err = parse_err("function f() { return foo(1; }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_missing_comma_in_call() {
        let err = parse_err("function f() { return foo(1 2); }");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_block() {
        let err = parse_err("function f() { ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for() {
        let err = parse_err("function f() { for (i = 0; ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_params() {
        let err = parse_err("function f(a, ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_decl() {
        let err = parse_err("function f() { var x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_if() {
        let err = parse_err("function f() { if (");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_while() {
        let err = parse_err("function f() { while (");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_else() {
        let err = parse_err("function f() { if (true) {} else ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for_body() {
        let err = parse_err("function f() { for (;;) ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for_init() {
        let err = parse_err("function f() { for (var x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for_update() {
        let err = parse_err("function f() { for (;; x + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for_cond() {
        let err = parse_err("function f() { for (; x < ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_block_nested() {
        let err = parse_err("function f() { { { ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_assign() {
        let err = parse_err("function f() { x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_binary() {
        let err = parse_err("function f() { return 1 + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_unary() {
        let err = parse_err("function f() { return - ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_call() {
        let err = parse_err("function f() { return foo(1, ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_paren_expr() {
        let err = parse_err("function f() { return (1 + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_assign_chain() {
        let err = parse_err("function f() { a = b = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_if_cond() {
        let err = parse_err("function f() { if (x ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_while_cond() {
        let err = parse_err("function f() { while (x ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for_cond_expr() {
        let err = parse_err("function f() { for (; x ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_var_decl() {
        let err = parse_err("function f() { var x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_let_decl() {
        let err = parse_err("function f() { let x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_const_decl() {
        let err = parse_err("function f() { const x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_decl_multi() {
        let err = parse_err("function f() { var a = 1, b = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_if_then() {
        let err = parse_err("function f() { if (true) ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_else_then() {
        let err = parse_err("function f() { if (true) {} else ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_for_body_stmt() {
        let err = parse_err("function f() { for (;;) ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_block_stmt() {
        let err = parse_err("function f() { { ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_expr_stmt() {
        let err = parse_err("function f() { 1 + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_return_expr() {
        let err = parse_err("function f() { return 1 + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_unary_arg() {
        let err = parse_err("function f() { return ! ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_call_callee() {
        let err = parse_err("function f() { return ( ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_assign_right() {
        let err = parse_err("function f() { return x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_binary_right() {
        let err = parse_err("function f() { return 1 + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_paren_expr_inner() {
        let err = parse_err("function f() { return (1 + ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_call_arg() {
        let err = parse_err("function f() { return foo(1, ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_assign_chain_right() {
        let err = parse_err("function f() { a = b = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_if_cond_expr() {
        let err = parse_err("function f() { if (x ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_while_cond_expr() {
        let err = parse_err("function f() { while (x ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_var_decl_init() {
        let err = parse_err("function f() { var x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_let_decl_init() {
        let err = parse_err("function f() { let x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_const_decl_init() {
        let err = parse_err("function f() { const x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_decl_multi_init() {
        let err = parse_err("function f() { var a = 1, b = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_if_then_stmt() {
        let err = parse_err("function f() { if (true) ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_error_unexpected_eof_in_const_decl_initializer() {
        let err = parse_err("function f() { return const x = ");
        assert!(err.code.as_str().contains("PARSE"));
    }

    #[test]
    fn parse_literal_0() {
        let _ = parse_ok("function f() { return 0; }");
    }
    #[test]
    fn parse_literal_1() {
        let _ = parse_ok("function f() { return 1; }");
    }
    #[test]
    fn parse_literal_100() {
        let _ = parse_ok("function f() { return 100; }");
    }
    #[test]
    fn parse_literal_neg1() {
        let _ = parse_ok("function f() { return -1; }");
    }
    #[test]
    fn parse_empty_func_a() {
        let _ = parse_ok("function a() {}");
    }
    #[test]
    fn parse_empty_func_b() {
        let _ = parse_ok("function b() {}");
    }
    #[test]
    fn parse_return_a() {
        let _ = parse_ok("function f() { return a; }");
    }
    #[test]
    fn parse_return_b() {
        let _ = parse_ok("function f() { return b; }");
    }
    #[test]
    fn parse_add_0_1() {
        let _ = parse_ok("function f() { return 0 + 1; }");
    }
    #[test]
    fn parse_add_10_20() {
        let _ = parse_ok("function f() { return 10 + 20; }");
    }
    #[test]
    fn parse_sub_5_2() {
        let _ = parse_ok("function f() { return 5 - 2; }");
    }
    #[test]
    fn parse_var_a() {
        let _ = parse_ok("function f() { var a; }");
    }
    #[test]
    fn parse_var_b() {
        let _ = parse_ok("function f() { var b; }");
    }
    #[test]
    fn parse_let_a() {
        let _ = parse_ok("function f() { let a = 1; }");
    }
    #[test]
    fn parse_const_a() {
        let _ = parse_ok("function f() { const a = 1; }");
    }
    #[test]
    fn parse_if_true() {
        let _ = parse_ok("function f() { if (true) return 1; }");
    }
    #[test]
    fn parse_if_false() {
        let _ = parse_ok("function f() { if (false) return 1; }");
    }
    #[test]
    fn parse_while_true() {
        let _ = parse_ok("function f() { while (true) return 1; }");
    }
    #[test]
    fn parse_block_one() {
        let _ = parse_ok("function f() { { return 1; } }");
    }
    #[test]
    fn parse_block_two() {
        let _ = parse_ok("function f() { { { return 1; } } }");
    }
    #[test]
    fn parse_expr_1() {
        let _ = parse_ok("function f() { 1; }");
    }
    #[test]
    fn parse_expr_2() {
        let _ = parse_ok("function f() { 2; }");
    }
    #[test]
    fn parse_expr_identity() {
        let _ = parse_ok("function f() { x; }");
    }
    #[test]
    fn parse_call_one_arg_only() {
        let _ = parse_ok("function f() { return foo(1); }");
    }
    #[test]
    fn parse_call_one_arg_num() {
        let _ = parse_ok("function f() { return f(1); }");
    }
    #[test]
    fn parse_return_empty() {
        let _ = parse_ok("function f() { return; }");
    }
    #[test]
    fn parse_empty_statement() {
        let script = parse_ok("function f() { ; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                assert!(matches!(&b.body[0], Statement::Empty(_)));
                return;
            }
        }
        panic!("expected empty statement in block");
    }
    #[test]
    fn parse_try_catch() {
        let script = parse_ok("function f() { try { throw 1; } catch (e) { return e; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Try(t) = &b.body[0] {
                    assert_eq!(t.catch_param.as_deref(), Some("e"));
                    assert!(t.catch_body.is_some());
                    return;
                }
            }
        }
        panic!("expected try/catch in block");
    }

    #[test]
    fn parse_try_optional_catch_binding() {
        let script = parse_ok("function f() { try { throw 1; } catch { return 42; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Try(t) = &b.body[0] {
                    assert!(t.catch_param.is_none());
                    assert!(t.catch_body.is_some());
                    return;
                }
            }
        }
        panic!("expected try/catch without param in block");
    }

    #[test]
    fn for_loop_head_declarations_need_initializers_where_required() {
        for source in ["for (const x; ; ) ;", "for (const x = 5, y; ; ) ;", "for (let [z]; ; ) ;", "for (var {z}; ; ) ;"] {
            parse_err(source);
        }
        for source in ["for (let x; ; ) break;", "for (var x, y = 1; ; ) break;", "for (const x = 1; ; ) break;"] {
            parse_ok(source);
        }
    }

    #[test]
    fn slash_after_yield_divides_outside_generators_and_starts_a_regexp_inside() {
        let divided = crate::driver::Driver::run("function main() { var yield = 12, a = 3, b = 6, g = 2; return yield / a; }").unwrap();
        assert_eq!(divided, 4);
        let matched = crate::driver::Driver::run_to_string("function main() { function* g() { yield /a/.source; } return g().next().value; }").unwrap();
        assert_eq!(matched, "a");
    }

    #[test]
    fn parse_try_catch_pattern_binding() {
        let script = parse_ok("function f() { try { throw {}; } catch ({ e }) { return e; } }");
        if let Statement::FunctionDecl(f) = &script.body[0]
            && let Statement::Block(b) = &*f.body
            && let Statement::Try(t) = &b.body[0]
        {
            let Some(catch_param_name) = t.catch_param.as_deref() else {
                panic!("expected synthetic catch parameter name");
            };
            assert!(catch_param_name.starts_with("__catch_param_"));

            let Some(catch_body) = &t.catch_body else {
                panic!("expected catch body");
            };
            if let Statement::Block(catch_block) = catch_body.as_ref() {
                if let Statement::LetDecl(let_declaration) = &catch_block.body[0]
                    && let Some(first_declarator) = let_declaration.declarations.first()
                {
                    assert!(matches!(
                        first_declarator.binding,
                        Binding::ObjectPattern(_)
                    ));
                    return;
                }
            }
        }
        panic!("expected rewritten catch pattern binding");
    }

    #[test]
    fn parse_switch() {
        let script = parse_ok(
            "function f() { switch (x) { case 1: return 1; case 2: return 2; default: return 0; } }",
        );
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Switch(s) = &b.body[0] {
                    assert_eq!(s.cases.len(), 3);
                    assert!(s.cases[0].test.is_some());
                    assert!(s.cases[1].test.is_some());
                    assert!(s.cases[2].test.is_none());
                    return;
                }
            }
        }
        panic!("expected switch in block");
    }

    #[test]
    fn parse_for_in() {
        let script = parse_ok("function f() { for (let x in obj) { return x; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::ForIn(s) = &b.body[0] {
                    assert!(matches!(s.left, ForInOfLeft::LetDecl(ref n) if n == "x"));
                    return;
                }
            }
        }
        panic!("expected for-in in block");
    }

    #[test]
    fn parse_with_statement() {
        let script = parse_ok("function f() { with (obj) { return x; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::With(w) = &b.body[0] {
                    assert!(matches!(w.object.as_ref(), Expression::Identifier(_)));
                    return;
                }
            }
        }
        panic!("expected with statement in block");
    }

    #[test]
    fn parse_for_of() {
        let script = parse_ok("function f() { for (const x of arr) { return x; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::ForOf(s) = &b.body[0] {
                    assert!(!s.is_await);
                    assert!(matches!(s.left, ForInOfLeft::ConstDecl(ref n) if n == "x"));
                    return;
                }
            }
        }
        panic!("expected for-of in block");
    }

    #[test]
    fn parse_for_await_of() {
        let script = parse_ok("async function f() { for await (const x of arr) { return x; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::ForOf(s) = &b.body[0] {
                    assert!(s.is_await);
                    assert!(matches!(s.left, ForInOfLeft::ConstDecl(ref n) if n == "x"));
                    return;
                }
            }
        }
        panic!("expected for-await-of in block");
    }

    #[test]
    fn parse_for_await_outside_async_is_error() {
        let err = parse_err("function f() { for await (const x of arr) { return x; } }");
        assert_eq!(err.code, ErrorCode::ParseForInOfDecl);
    }

    #[test]
    fn parse_for_of_with_destructuring_declaration() {
        let script = parse_ok("function f() { for (let { x: y = 1 } of arr) { return y; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::ForOf(s) = &b.body[0] {
                    if let ForInOfLeft::LetBinding(Binding::ObjectPattern(props)) = &s.left {
                        assert_eq!(props.len(), 1);
                        assert_eq!(props[0].key, "x");
                        if let crate::frontend::ast::ObjectPatternTarget::Ident(n) =
                            &props[0].target
                        {
                            assert_eq!(n, "y");
                        } else {
                            panic!("expected Ident target");
                        }
                        assert!(props[0].default_init.is_some());
                        return;
                    }
                }
            }
        }
        panic!("expected for-of with object destructuring binding");
    }

    #[test]
    fn parse_for_of_with_destructuring_assignment_pattern() {
        let script = parse_ok("function f() { let y; for ({ x: y = 1 } of arr) { return y; } }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::ForOf(s) = &b.body[1] {
                    if let ForInOfLeft::Pattern(Binding::ObjectPattern(props)) = &s.left {
                        assert_eq!(props.len(), 1);
                        assert_eq!(props[0].key, "x");
                        if let crate::frontend::ast::ObjectPatternTarget::Ident(n) =
                            &props[0].target
                        {
                            assert_eq!(n, "y");
                        } else {
                            panic!("expected Ident target");
                        }
                        assert!(props[0].default_init.is_some());
                        return;
                    }
                }
            }
        }
        panic!("expected for-of with assignment pattern");
    }

    #[test]
    fn parse_for_of_assignment_pattern_sets_anonymous_function_name() {
        let script = parse_ok(
            "function f() { let fn; for ({ x: fn = function() {} } of arr) { return fn; } }",
        );
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::ForOf(s) = &b.body[1] {
                    if let ForInOfLeft::Pattern(Binding::ObjectPattern(props)) = &s.left {
                        if let Some(default_init) = &props[0].default_init {
                            if let Expression::FunctionExpr(function_expr) = default_init.as_ref() {
                                assert_eq!(function_expr.name.as_deref(), Some("fn"));
                                return;
                            }
                        }
                    }
                }
            }
        }
        panic!("expected anonymous function default initializer to be renamed");
    }

    #[test]
    fn parse_throw() {
        let script = parse_ok("function f() { throw 42; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::Throw(t) = &b.body[0] {
                    if let Expression::Literal(e) = t.argument.as_ref() {
                        assert!(matches!(e.value, LiteralValue::Int(42)));
                        return;
                    }
                }
            }
        }
        panic!("expected throw 42 in block");
    }

    #[test]
    fn parse_destructuring_object() {
        let script = parse_ok("function f() { let { x, y } = obj; return x + y; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::LetDecl(l) = &b.body[0] {
                    let d = &l.declarations[0];
                    if let crate::frontend::ast::Binding::ObjectPattern(props) = &d.binding {
                        assert_eq!(props.len(), 2);
                        assert_eq!(props[0].key, "x");
                        if let crate::frontend::ast::ObjectPatternTarget::Ident(n) =
                            &props[0].target
                        {
                            assert_eq!(n, "x");
                        } else {
                            panic!("expected Ident target");
                        }
                        assert!(props[0].shorthand);
                        assert_eq!(props[1].key, "y");
                        if let crate::frontend::ast::ObjectPatternTarget::Ident(n) =
                            &props[1].target
                        {
                            assert_eq!(n, "y");
                        } else {
                            panic!("expected Ident target");
                        }
                        return;
                    }
                }
            }
        }
        panic!("expected object destructuring");
    }

    #[test]
    fn parse_destructuring_array() {
        let script = parse_ok("function f() { let [a, b] = arr; return a + b; }");
        if let Statement::FunctionDecl(f) = &script.body[0] {
            if let Statement::Block(b) = &*f.body {
                if let Statement::LetDecl(l) = &b.body[0] {
                    let d = &l.declarations[0];
                    if let crate::frontend::ast::Binding::ArrayPattern(elems) = &d.binding {
                        assert_eq!(elems.len(), 2);
                        assert!(matches!(
                            elems[0].binding,
                            Some(crate::frontend::ast::Binding::Ident(ref name)) if name == "a"
                        ));
                        assert!(matches!(
                            elems[1].binding,
                            Some(crate::frontend::ast::Binding::Ident(ref name)) if name == "b"
                        ));
                        return;
                    }
                }
            }
        }
        panic!("expected array destructuring");
    }

    #[test]
    fn parse_script_var() {
        let _ = parse_ok("var x = 1;");
    }
    #[test]
    fn parse_script_let() {
        let _ = parse_ok("let x = 1;");
    }
    #[test]
    fn parse_script_const() {
        let _ = parse_ok("const x = 1;");
    }
    #[test]
    fn parse_script_expr() {
        let _ = parse_ok("1;");
    }
    #[test]
    fn parse_script_if() {
        let _ = parse_ok("if (true) return 1;");
    }
    #[test]
    fn parse_script_while() {
        let _ = parse_ok("while (false) {}");
    }
    #[test]
    fn parse_unary_minus_one() {
        let _ = parse_ok("function f() { return -1; }");
    }
    #[test]
    fn parse_unary_plus_one() {
        let _ = parse_ok("function f() { return +1; }");
    }
    #[test]
    fn parse_unary_not_false() {
        let _ = parse_ok("function f() { return !false; }");
    }
    #[test]
    fn parse_literal_str_empty() {
        let _ = parse_ok(r#"function f() { return ""; }"#);
    }
    #[test]
    fn parse_literal_str_a() {
        let _ = parse_ok(r#"function f() { return "a"; }"#);
    }
    #[test]
    fn parse_literal_str_ab() {
        let _ = parse_ok(r#"function f() { return "ab"; }"#);
    }
    #[test]
    fn parse_literal_str_single() {
        let _ = parse_ok("function f() { return 'x'; }");
    }
    #[test]
    fn parse_literal_num_0() {
        let _ = parse_ok("function f() { return 0.0; }");
    }
    #[test]
    fn parse_literal_num_1_5() {
        let _ = parse_ok("function f() { return 1.5; }");
    }
    #[test]
    fn parse_var_init_0() {
        let _ = parse_ok("function f() { var x = 0; }");
    }
    #[test]
    fn parse_var_init_1() {
        let _ = parse_ok("function f() { var x = 1; }");
    }
    #[test]
    fn parse_let_init_0() {
        let _ = parse_ok("function f() { let x = 0; }");
    }
    #[test]
    fn parse_const_init_0() {
        let _ = parse_ok("function f() { const x = 0; }");
    }
    #[test]
    fn parse_var_multi_a_b() {
        let _ = parse_ok("function f() { var a, b; }");
    }
    #[test]
    fn parse_let_multi() {
        let _ = parse_ok("function f() { let a = 1, b = 2; }");
    }
    #[test]
    fn parse_const_multi() {
        let _ = parse_ok("function f() { const a = 1, b = 2; }");
    }
    #[test]
    fn parse_if_else_simple() {
        let _ = parse_ok("function f() { if (true) return 1; else return 2; }");
    }
    #[test]
    fn parse_while_simple() {
        let _ = parse_ok("function f() { while (true) return 1; }");
    }
    #[test]
    fn parse_block_simple() {
        let _ = parse_ok("function f() { if (true) { return 1; } }");
    }
    #[test]
    fn parse_multi_var_return() {
        let _ = parse_ok("function f() { var x = 1; return x; }");
    }
    #[test]
    fn parse_multi_let_return() {
        let _ = parse_ok("function f() { let x = 1; return x; }");
    }
    #[test]
    fn parse_nested_block_return() {
        let _ = parse_ok("function f() { { return 1; } }");
    }
    #[test]
    fn parse_identifier_x() {
        let _ = parse_ok("function f() { return x; }");
    }
    #[test]
    fn parse_identifier_y() {
        let _ = parse_ok("function f() { return y; }");
    }
    #[test]
    fn parse_identifier_foo() {
        let _ = parse_ok("function f() { return foo; }");
    }
    #[test]
    fn parse_add_identifiers() {
        let _ = parse_ok("function f() { return a + b; }");
    }
    #[test]
    fn parse_sub_identifiers() {
        let _ = parse_ok("function f() { return a - b; }");
    }
    #[test]
    fn parse_add_three() {
        let _ = parse_ok("function f() { return 1 + 2 + 3; }");
    }
    #[test]
    fn parse_sub_three() {
        let _ = parse_ok("function f() { return 10 - 2 - 1; }");
    }
    #[test]
    fn parse_number_int() {
        let _ = parse_ok("function f() { return 999; }");
    }
    #[test]
    fn parse_number_float() {
        let _ = parse_ok("function f() { return 0.5; }");
    }
    #[test]
    fn parse_number_decimal_leading_dot() {
        let _ = parse_ok("function f() { return .5; }");
    }
    #[test]
    fn parse_number_int_large() {
        let _ = parse_ok("function f() { return 12345; }");
    }
    #[test]
    fn parse_return_semicolon() {
        let _ = parse_ok("function f() { return 1; }");
    }
    #[test]
    fn parse_return_no_semi() {
        let _ = parse_ok("function f() { return 1 }");
    }
    #[test]
    fn parse_expr_semicolon() {
        let _ = parse_ok("function f() { 1; }");
    }
    #[test]
    fn parse_expr_no_semi() {
        let _ = parse_ok("function f() { 1; }");
    }
    #[test]
    fn parse_func_main() {
        let _ = parse_ok("function main() { return 0; }");
    }
    #[test]
    fn parse_func_foo() {
        let _ = parse_ok("function foo() { return 0; }");
    }
    #[test]
    fn parse_func_bar() {
        let _ = parse_ok("function bar() { return 0; }");
    }
    #[test]
    fn parse_script_var_func() {
        let _ = parse_ok("var x = 1; function f() { return x; }");
    }
    #[test]
    fn parse_script_two_var() {
        let _ = parse_ok("var a = 1; var b = 2;");
    }
    #[test]
    fn parse_script_two_let() {
        let _ = parse_ok("let a = 1; let b = 2;");
    }
    #[test]
    fn parse_script_two_const() {
        let _ = parse_ok("const a = 1; const b = 2;");
    }
    #[test]
    fn parse_script_func_var() {
        let _ = parse_ok("var x = 1; function f() { return x; }");
    }
    #[test]
    fn parse_script_two_func() {
        let _ = parse_ok("var a = 1; var b = 2;");
    }
    #[test]
    fn parse_if_block_else() {
        let _ = parse_ok("function f() { if (true) return 1; else return 2; }");
    }
    #[test]
    fn parse_while_block_stmt() {
        let _ = parse_ok("function f() { while (true) { return 1; } }");
    }
    #[test]
    fn parse_add_literal() {
        let _ = parse_ok("function f() { return 1 + 2; }");
    }
    #[test]
    fn parse_sub_literal() {
        let _ = parse_ok("function f() { return 5 - 3; }");
    }
    #[test]
    fn parse_true_literal() {
        let _ = parse_ok("function f() { return true; }");
    }
    #[test]
    fn parse_false_literal() {
        let _ = parse_ok("function f() { return false; }");
    }
    #[test]
    fn parse_null_literal() {
        let _ = parse_ok("function f() { return null; }");
    }

    #[test]
    fn parse_member_keyword_property_names() {
        let _ = parse_ok("function f() { return obj.with + obj.delete; }");
    }

    #[test]
    fn parse_object_literal_shorthand_and_methods() {
        let _ = parse_ok(
            "function f() { let value = 1; return { value, with: 2, delete() { return value; }, return() { return 3; } }; }",
        );
    }

    #[test]
    fn parse_object_literal_accessors() {
        let script = parse_ok(
            "({ get 0() { return 1; }, set [Symbol.match](value) { this.value = value; } });",
        );
        if let Statement::Expression(expr_stmt) = &script.body[0]
            && let Expression::ObjectLiteral(object_literal) = expr_stmt.expression.as_ref()
        {
            assert_eq!(object_literal.properties.len(), 2);
            let ObjectPropertyOrSpread::Property(first) = &object_literal.properties[0] else {
                panic!("expected first property");
            };
            assert!(matches!(first.kind, ObjectPropertyKind::Get));
            assert!(matches!(&first.key, ObjectPropertyKey::Static(s) if s == "0"));

            let ObjectPropertyOrSpread::Property(second) = &object_literal.properties[1] else {
                panic!("expected second property");
            };
            assert!(matches!(second.kind, ObjectPropertyKind::Set));
            assert!(matches!(&second.key, ObjectPropertyKey::Computed(_)));
            return;
        }
        panic!("expected object literal with accessor properties");
    }

    #[test]
    fn parse_object_literal_method_named_get() {
        let script = parse_ok("({ get() { return 1; } });");
        if let Statement::Expression(expr_stmt) = &script.body[0]
            && let Expression::ObjectLiteral(object_literal) = expr_stmt.expression.as_ref()
        {
            let ObjectPropertyOrSpread::Property(property) = &object_literal.properties[0] else {
                panic!("expected property");
            };
            assert!(matches!(property.kind, ObjectPropertyKind::Data));
            assert!(matches!(&property.key, ObjectPropertyKey::Static(s) if s == "get"));
            return;
        }
        panic!("expected object literal method named get");
    }

    #[test]
    fn parse_tagged_template_call() {
        let script = parse_ok("tag`hello ${name}`;");
        if let Statement::Expression(expr_stmt) = &script.body[0] {
            if let Expression::Call(call) = expr_stmt.expression.as_ref() {
                assert_eq!(call.args.len(), 2);
                return;
            }
        }
        panic!("expected tagged template to parse as call expression");
    }

    #[test]
    fn parse_member_unicode_escape_property() {
        let _ = parse_ok("function main() { return groups.\\u03C0; }");
    }

    #[test]
    fn parse_object_literal_computed_keys() {
        let script = parse_ok("({ [key]: 1, ['y']: 2 });");
        if let Statement::Expression(expr_stmt) = &script.body[0] {
            if let Expression::ObjectLiteral(object_literal) = expr_stmt.expression.as_ref() {
                if let ObjectPropertyOrSpread::Property(p0) = &object_literal.properties[0] {
                    assert!(matches!(&p0.key, ObjectPropertyKey::Computed(_)));
                } else {
                    panic!("expected property");
                }
                if let ObjectPropertyOrSpread::Property(p1) = &object_literal.properties[1] {
                    assert!(matches!(&p1.key, ObjectPropertyKey::Computed(_)));
                } else {
                    panic!("expected property");
                }
                return;
            }
        }
        panic!("expected object literal with computed keys");
    }

    #[test]
    fn parse_object_literal_shorthand_and_computed_mixed() {
        let script = parse_ok("({ a, [x]: 1, b });");
        if let Statement::Expression(expr_stmt) = &script.body[0] {
            if let Expression::ObjectLiteral(object_literal) = expr_stmt.expression.as_ref() {
                assert_eq!(object_literal.properties.len(), 3);
                if let ObjectPropertyOrSpread::Property(p0) = &object_literal.properties[0] {
                    assert!(matches!(&p0.key, ObjectPropertyKey::Static(s) if s == "a"));
                } else {
                    panic!("expected property");
                }
                if let ObjectPropertyOrSpread::Property(p1) = &object_literal.properties[1] {
                    assert!(matches!(&p1.key, ObjectPropertyKey::Computed(_)));
                } else {
                    panic!("expected property");
                }
                if let ObjectPropertyOrSpread::Property(p2) = &object_literal.properties[2] {
                    assert!(matches!(&p2.key, ObjectPropertyKey::Static(s) if s == "b"));
                } else {
                    panic!("expected property");
                }
                return;
            }
        }
        panic!("expected object literal with shorthand and computed keys");
    }

    #[test]
    fn string_escape_newline_tab() {
        assert_eq!(process_string_escapes("\\n"), "\n");
        assert_eq!(process_string_escapes("\\t"), "\t");
        assert_eq!(process_string_escapes("\\r"), "\r");
        assert_eq!(process_string_escapes("\\\\"), "\\");
    }

    #[test]
    fn string_escape_hex() {
        assert_eq!(process_string_escapes("\\x00"), "\x00");
        assert_eq!(process_string_escapes("\\x41"), "A");
        assert_eq!(process_string_escapes("\\ud83d\\ude00"), "\u{1F600}");
        assert_eq!(process_string_escapes("\\uD83D\\uDE00"), "\u{1F600}");
        assert_eq!(process_string_escapes("\\xFF"), "\u{FF}");
    }

    #[test]
    fn string_escape_unicode() {
        assert_eq!(process_string_escapes("\\u0041"), "A");
        assert_eq!(process_string_escapes("\\u{1F600}"), "\u{1F600}");
        assert_eq!(process_string_escapes("\\u{0}"), "\u{0}");
    }

    #[test]
    fn string_escape_null() {
        assert_eq!(process_string_escapes("\\0"), "\0");
        assert_eq!(process_string_escapes("\\0a"), "\0a");
    }
}

/// The value of a numeric literal: decimal (with fraction and exponent),
/// `0x`/`0o`/`0b`, legacy octal (`017`) and `_` separators. Integral
/// values that fit an `i64` stay integers.
pub(crate) fn numeric_literal(lexeme: &str) -> LiteralValue {
    let text: String = lexeme.chars().filter(|c| *c != '_').collect();
    let radix_digits = |digits: &str, radix: u32| -> f64 {
        digits.chars().fold(0.0, |value, c| value * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)))
    };
    let lower = text.to_ascii_lowercase();
    let value = if let Some(hex) = lower.strip_prefix("0x") {
        radix_digits(hex, 16)
    } else if let Some(octal) = lower.strip_prefix("0o") {
        radix_digits(octal, 8)
    } else if let Some(binary) = lower.strip_prefix("0b") {
        radix_digits(binary, 2)
    } else if text.len() > 1 && text.starts_with('0') && text.chars().all(|c| c.is_ascii_digit()) {
        if text.chars().all(|c| ('0'..='7').contains(&c)) { radix_digits(&text[1..], 8) } else { text.parse().unwrap_or(f64::NAN) }
    } else {
        text.parse().unwrap_or(f64::NAN)
    };
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 && !(value == 0.0 && value.is_sign_negative()) {
        LiteralValue::Int(value as i64)
    } else {
        LiteralValue::Number(value)
    }
}

/// The decimal text of a BigInt literal (`0x1fn`, `0o7n`, `0b1n` and decimal forms).
fn bigint_literal_decimal(lexeme: &str) -> String {
    let digits = lexeme.trim_end_matches(['n', 'N']).replace('_', "");
    let lower = digits.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return crate::runtime::bigint::BigInt::parse_radix(rest, radix)
                .map(|b| b.to_decimal())
                .unwrap_or(digits);
        }
    }
    digits
}
