//! Expressions come from project files, the clipboard and the agent: a
//! crafted one must give an error, never overflow the stack. Each case runs
//! on a thread with a 2 MiB stack (as the app's worker threads have), so a
//! debug build proves parse, eval and drop are bounded.

use lsr_core::expr::{EvalError, Expr, MAX_EXPR_DEPTH, MAX_EXPR_LEN, MAX_EXPR_NESTING, NotNative};

struct Env0;
impl lsr_core::expr::Env for Env0 {
    fn time(&self) -> f64 {
        0.0
    }
    fn frame(&self) -> f64 {
        0.0
    }
    fn me_digits(&self) -> Option<f64> {
        None
    }
    fn param(&self, node: usize, _: &str, _: Option<usize>) -> Result<f64, EvalError> {
        Err(EvalError::NoParam(node))
    }
    fn channel(&self, node: usize, _: &str) -> Result<f64, EvalError> {
        Err(EvalError::NoChannel(node))
    }
}

/// Runs `f` on a thread with a 2 MiB stack and returns its result.
fn small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

/// Parses `src` and evaluates it if it parsed: both must return.
fn parse_and_eval(src: String) -> Result<f64, String> {
    small_stack(move || {
        let e = Expr::parse(&src).map_err(|NotNative(m)| m)?;
        e.eval(&Env0).map_err(|err| err.message(&e))
    })
}

#[test]
fn deep_parentheses_are_an_error() {
    let n = 100_000;
    let src = format!("{}1{}", "(".repeat(n), ")".repeat(n));
    let err = parse_and_eval(src).unwrap_err();
    assert!(
        err.contains("too long") || err.contains("too deeply"),
        "{err}"
    );
    // Under the length limit, nesting is what stops it.
    let n = MAX_EXPR_NESTING + 1;
    let src = format!("{}1{}", "(".repeat(n), ")".repeat(n));
    assert_eq!(
        parse_and_eval(src).unwrap_err(),
        "expression is nested too deeply"
    );
}

#[test]
fn long_unary_chains_are_an_error() {
    for (op, n) in [
        ("-", 100_000),
        ("+", 100_000),
        ("not ", 20_000),
        ("2**", 30_000),
    ] {
        let src = format!("{}1", op.repeat(n));
        let err = parse_and_eval(src).unwrap_err();
        assert!(
            err.contains("too long") || err.contains("too deeply"),
            "{op}: {err}"
        );
        let src = format!("{}1", op.repeat(MAX_EXPR_NESTING + 1));
        assert_eq!(
            parse_and_eval(src).unwrap_err(),
            "expression is nested too deeply",
            "{op}"
        );
    }
}

#[test]
fn long_operator_chains_are_an_error() {
    // 100,000 terms: over the length limit.
    let src = vec!["1"; 100_000].join("+");
    assert_eq!(parse_and_eval(src).unwrap_err(), "expression is too long");
    // Under the length limit but deeper than the tree limit: refused, and
    // the partly built tree is dropped without overflowing.
    for op in ["+", "*", " and ", " or ", "-"] {
        let terms = (MAX_EXPR_LEN + op.len()) / (op.len() + 1);
        let src = vec!["1"; terms].join(op);
        assert!(src.len() <= MAX_EXPR_LEN);
        assert_eq!(
            parse_and_eval(src).unwrap_err(),
            "expression is nested too deeply",
            "{op}"
        );
    }
}

#[test]
fn the_deepest_allowed_expressions_evaluate() {
    // A chain as deep as the tree limit allows.
    let src = vec!["1"; MAX_EXPR_DEPTH].join("+");
    assert_eq!(parse_and_eval(src).unwrap(), MAX_EXPR_DEPTH as f64);
    // Nested calls and parentheses as deep as nesting allows, each level
    // with a short chain, mixing the evaluator's call paths.
    let levels = MAX_EXPR_NESTING / 2 - 1;
    let mut src = String::from("1");
    for _ in 0..levels {
        src = format!("abs(({src}) + 1 - 1)");
    }
    assert_eq!(parse_and_eval(src).unwrap(), 1.0);
    // Ordinary nesting is untouched.
    let src = format!("{}1{}", "(".repeat(40), ")".repeat(40));
    assert_eq!(parse_and_eval(src).unwrap(), 1.0);
    assert_eq!(parse_and_eval("-".repeat(40) + "1").unwrap(), 1.0);
}
