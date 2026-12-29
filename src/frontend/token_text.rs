//! The words and punctuation that are tokens of their own.

use super::token_type::TokenType;

pub(super) fn keyword(word: &str) -> Option<TokenType> {
    if !matches!(word.as_bytes(), [b'a'..=b'y', _, ..]) || word.len() > 10 {
        return None;
    }
    Some(match word {
        "break" => TokenType::Break,
        "case" => TokenType::Case,
        "catch" => TokenType::Catch,
        "class" => TokenType::Class,
        "const" => TokenType::Const,
        "continue" => TokenType::Continue,
        "debugger" => TokenType::Debugger,
        "default" => TokenType::Default,
        "delete" => TokenType::Delete,
        "do" => TokenType::Do,
        "else" => TokenType::Else,
        "export" => TokenType::Export,
        "extends" => TokenType::Extends,
        "finally" => TokenType::Finally,
        "for" => TokenType::For,
        "function" => TokenType::Function,
        "if" => TokenType::If,
        "import" => TokenType::Import,
        "in" => TokenType::In,
        "instanceof" => TokenType::Instanceof,
        "of" => TokenType::Of,
        "let" => TokenType::Let,
        "new" => TokenType::New,
        "return" => TokenType::Return,
        "super" => TokenType::Super,
        "switch" => TokenType::Switch,
        "this" => TokenType::This,
        "throw" => TokenType::Throw,
        "try" => TokenType::Try,
        "typeof" => TokenType::Typeof,
        "var" => TokenType::Var,
        "void" => TokenType::Void,
        "while" => TokenType::While,
        "with" => TokenType::With,
        "yield" => TokenType::Yield,
        "async" => TokenType::Async,
        "await" => TokenType::Await,
        "null" => TokenType::Null,
        "true" => TokenType::True,
        "false" => TokenType::False,
        _ => return None,
    })
}

/// The longest punctuator `bytes` starts with, of those that take more than their first character to tell.
pub(super) fn punctuator(bytes: &[u8]) -> Option<(TokenType, &'static str)> {
    let known: &[(&'static str, TokenType)] = match bytes.first()? {
        b'=' => &[("===", TokenType::StrictEqual), ("==", TokenType::Equal), ("=>", TokenType::Arrow), ("=", TokenType::Assign)],
        b'!' => &[("!==", TokenType::StrictNotEqual), ("!=", TokenType::NotEqual), ("!", TokenType::LogicalNot)],
        b'<' => &[("<<=", TokenType::LeftShiftAssign), ("<=", TokenType::LessEqual), ("<<", TokenType::LeftShift), ("<", TokenType::LessThan)],
        b'>' => &[(">>>=", TokenType::UnsignedRightShiftAssign), (">>=", TokenType::RightShiftAssign), (">>>", TokenType::UnsignedRightShift), (">=", TokenType::GreaterEqual), (">>", TokenType::RightShift), (">", TokenType::GreaterThan)],
        b'*' => &[("**=", TokenType::ExponentAssign), ("**", TokenType::Exponent), ("*=", TokenType::MultiplyAssign), ("*", TokenType::Multiply)],
        b'&' => &[("&&=", TokenType::LogicalAndAssign), ("&&", TokenType::LogicalAnd), ("&=", TokenType::BitwiseAndAssign), ("&", TokenType::BitwiseAnd)],
        b'|' => &[("||=", TokenType::LogicalOrAssign), ("||", TokenType::LogicalOr), ("|=", TokenType::BitwiseOrAssign), ("|", TokenType::BitwiseOr)],
        b'?' => &[("??=", TokenType::NullishAssign), ("??", TokenType::NullishCoalescing), ("?.", TokenType::OptionalChaining), ("?", TokenType::Question)],
        b'+' => &[("++", TokenType::Increment), ("+=", TokenType::PlusAssign), ("+", TokenType::Plus)],
        b'-' => &[("--", TokenType::Decrement), ("-=", TokenType::MinusAssign), ("-", TokenType::Minus)],
        b'/' => &[("/=", TokenType::DivideAssign), ("/", TokenType::Divide)],
        b'%' => &[("%=", TokenType::ModuloAssign), ("%", TokenType::Modulo)],
        b'^' => &[("^=", TokenType::BitwiseXorAssign), ("^", TokenType::BitwiseXor)],
        b'.' => &[("...", TokenType::Spread), (".", TokenType::Dot)],
        b':' => &[(":", TokenType::Colon)],
        _ => return None,
    };
    known.iter().find(|(text, _)| bytes.starts_with(text.as_bytes())).map(|(text, token)| (token.clone(), *text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_punctuator_wins() {
        for (text, token) in [(">>>= 1", TokenType::UnsignedRightShiftAssign), (">>>1", TokenType::UnsignedRightShift), ("=== 42", TokenType::StrictEqual), ("=>", TokenType::Arrow), ("..x", TokenType::Dot), ("...x", TokenType::Spread), ("?.a", TokenType::OptionalChaining)] {
            assert_eq!(punctuator(text.as_bytes()).map(|(found, _)| found), Some(token), "{text}");
        }
        assert!(punctuator(b"@").is_none() && punctuator(b"").is_none());
    }

    #[test]
    fn only_whole_words_are_keywords() {
        assert_eq!(keyword("function"), Some(TokenType::Function));
        assert!(["func", "functions", "Function", "instanceofs", "x", ""].iter().all(|word| keyword(word).is_none()));
    }
}
