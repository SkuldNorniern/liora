//! Structured error codes for liora diagnostics.
//!
//! Format: LIORA-{CATEGORY}-{NUMBER}
//! Categories: PARSE (parser), EARLY (early errors), BC (bytecode/driver), RUN (runtime/driver)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    // Parser (LIORA-PARSE-xxx)
    /// Parser recursion limit exceeded
    ParseRecursionLimit,
    /// Unexpected end of input, expected token
    ParseUnexpectedEofExpected,
    /// Unexpected token, expected different token
    ParseUnexpectedToken,
    /// Unexpected end of input
    ParseUnexpectedEof,
    /// Unexpected end of input in expression
    ParseUnexpectedEofInExpr,
    /// Unexpected token in expression
    ParseUnexpectedTokenInExpr,
    /// try must have catch or finally
    ParseTryNeedsCatchOrFinally,
    /// Expected case or default in switch
    ParseSwitchExpectedCaseOrDefault,
    /// for-in/for-of declaration or binding error
    ParseForInOfDecl,
    /// Expected var, let, or const / nested destructuring
    ParseExpectedVarLetConst,
    /// Expected identifier or comma in array pattern
    ParseExpectedIdentOrComma,

    // Early errors (LIORA-EARLY-xxx)
    /// Duplicate parameter name
    EarlyDuplicateParam,
    /// Illegal return statement outside function
    EarlyReturnOutsideFunction,
    /// Duplicate lexical declaration (let/const)
    EarlyDuplicateLexical,
    /// Unknown label for break/continue
    EarlyUnknownLabel,
    /// Illegal break: not inside iteration or switch
    EarlyBreakOutsideIteration,
    /// Unknown label for continue
    EarlyContinueUnknownLabel,
    /// Illegal continue: not inside iteration
    EarlyContinueOutsideIteration,
    /// Strict reserved word used as binding/param
    EarlyStrictReserved,
    /// Assignment to something other than an identifier, member or pattern
    EarlyInvalidAssignmentTarget,

    // Bytecode / driver (LIORA-BC-xxx)
    /// No function to compile
    BcNoFunction,

    // Runtime / driver (LIORA-RUN-xxx)
    /// No main function found
    RunNoMain,
    /// Uncaught exception
    RunUncaughtException,
    /// Callee is not callable (not a function or builtin)
    RunCalleeNotFunction,
    /// VM stack underflow
    RunStackUnderflow,
    /// VM invalid opcode
    RunInvalidOpcode,
    /// VM invalid constant index
    RunInvalidConstIndex,
    /// VM invalid jump target
    RunInvalidJumpTarget,
    /// Infinite loop detected
    RunInfiniteLoopDetected,
    /// Execution cancelled (timeout)
    RunCancelled,
    /// Host instruction budget exhausted
    RunStepLimitExceeded,
    /// Host heap budget exhausted
    RunOutOfMemory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    Parse,
    Early,
    Bytecode,
    Runtime,
}

impl ErrorCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "PARSE",
            Self::Early => "EARLY",
            Self::Bytecode => "BC",
            Self::Runtime => "RUN",
        }
    }
}

impl ErrorCode {
    pub fn category(self) -> ErrorCategory {
        match self {
            Self::ParseRecursionLimit
            | Self::ParseUnexpectedEofExpected
            | Self::ParseUnexpectedToken
            | Self::ParseUnexpectedEof
            | Self::ParseUnexpectedEofInExpr
            | Self::ParseUnexpectedTokenInExpr
            | Self::ParseTryNeedsCatchOrFinally
            | Self::ParseSwitchExpectedCaseOrDefault
            | Self::ParseForInOfDecl
            | Self::ParseExpectedVarLetConst
            | Self::ParseExpectedIdentOrComma => ErrorCategory::Parse,
            Self::EarlyDuplicateParam
            | Self::EarlyReturnOutsideFunction
            | Self::EarlyDuplicateLexical
            | Self::EarlyUnknownLabel
            | Self::EarlyBreakOutsideIteration
            | Self::EarlyContinueUnknownLabel
            | Self::EarlyContinueOutsideIteration
            | Self::EarlyStrictReserved
            | Self::EarlyInvalidAssignmentTarget => ErrorCategory::Early,
            Self::BcNoFunction => ErrorCategory::Bytecode,
            Self::RunNoMain
            | Self::RunUncaughtException
            | Self::RunCalleeNotFunction
            | Self::RunStackUnderflow
            | Self::RunInvalidOpcode
            | Self::RunInvalidConstIndex
            | Self::RunInvalidJumpTarget
            | Self::RunInfiniteLoopDetected
            | Self::RunStepLimitExceeded
            | Self::RunOutOfMemory
            | Self::RunCancelled => ErrorCategory::Runtime,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ParseRecursionLimit => "LIORA-PARSE-001",
            Self::ParseUnexpectedEofExpected => "LIORA-PARSE-002",
            Self::ParseUnexpectedToken => "LIORA-PARSE-003",
            Self::ParseUnexpectedEof => "LIORA-PARSE-004",
            Self::ParseUnexpectedEofInExpr => "LIORA-PARSE-005",
            Self::ParseUnexpectedTokenInExpr => "LIORA-PARSE-006",
            Self::ParseTryNeedsCatchOrFinally => "LIORA-PARSE-007",
            Self::ParseSwitchExpectedCaseOrDefault => "LIORA-PARSE-008",
            Self::ParseForInOfDecl => "LIORA-PARSE-009",
            Self::ParseExpectedVarLetConst => "LIORA-PARSE-010",
            Self::ParseExpectedIdentOrComma => "LIORA-PARSE-011",

            Self::EarlyDuplicateParam => "LIORA-EARLY-001",
            Self::EarlyReturnOutsideFunction => "LIORA-EARLY-002",
            Self::EarlyDuplicateLexical => "LIORA-EARLY-003",
            Self::EarlyUnknownLabel => "LIORA-EARLY-004",
            Self::EarlyBreakOutsideIteration => "LIORA-EARLY-005",
            Self::EarlyContinueUnknownLabel => "LIORA-EARLY-006",
            Self::EarlyContinueOutsideIteration => "LIORA-EARLY-007",
            Self::EarlyStrictReserved => "LIORA-EARLY-008",
            Self::EarlyInvalidAssignmentTarget => "LIORA-EARLY-009",

            Self::BcNoFunction => "LIORA-BC-001",

            Self::RunNoMain => "LIORA-RUN-001",
            Self::RunUncaughtException => "LIORA-RUN-002",
            Self::RunCalleeNotFunction => "LIORA-RUN-003",
            Self::RunStackUnderflow => "LIORA-RUN-004",
            Self::RunInvalidOpcode => "LIORA-RUN-005",
            Self::RunInvalidConstIndex => "LIORA-RUN-006",
            Self::RunInfiniteLoopDetected => "LIORA-RUN-007",
            Self::RunCancelled => "LIORA-RUN-008",
            Self::RunStepLimitExceeded => "LIORA-RUN-010",
            Self::RunOutOfMemory => "LIORA-RUN-011",
            Self::RunInvalidJumpTarget => "LIORA-RUN-009",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_code_category_is_runtime() {
        assert_eq!(
            ErrorCode::RunCalleeNotFunction.category(),
            ErrorCategory::Runtime
        );
    }

    #[test]
    fn category_string_is_stable() {
        assert_eq!(ErrorCategory::Parse.as_str(), "PARSE");
        assert_eq!(ErrorCategory::Early.as_str(), "EARLY");
        assert_eq!(ErrorCategory::Bytecode.as_str(), "BC");
        assert_eq!(ErrorCategory::Runtime.as_str(), "RUN");
    }
}
