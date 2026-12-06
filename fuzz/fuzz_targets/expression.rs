//! The expression language on arbitrary text: parsing gives an expression
//! or an error, evaluating gives a number or an error, and the same input
//! gives the same result twice (bit for bit). The in-tree twin with a fixed
//! seed is `crates/lsr-core/tests/expr_fuzz.rs`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use lsr_core::expr::{CellAt, Env, EvalError, Expr, name_digits, python_refs};

/// An engine whose answers depend only on the question; the odd ones are
/// errors, infinities or NaN.
struct Fake;

fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn value(key: u64) -> Result<f64, EvalError> {
    match key % 8 {
        0 => Err(EvalError::NoParam(0)),
        1 => Ok(f64::NAN),
        2 => Ok(f64::INFINITY),
        3 => Ok(-0.0),
        _ => Ok((key % 1000) as f64 / 7.0 - 50.0),
    }
}

impl Env for Fake {
    fn time(&self) -> f64 {
        2.5
    }
    fn frame(&self) -> f64 {
        150.0
    }
    fn me_digits(&self) -> Option<f64> {
        Some(3.0)
    }
    fn param(&self, node: usize, param: &str, index: Option<usize>) -> Result<f64, EvalError> {
        value(hash(param) ^ node as u64 ^ index.map_or(0, |i| i as u64 + 1))
    }
    fn channel(&self, node: usize, channel: &str) -> Result<f64, EvalError> {
        value(hash(channel) ^ node as u64)
    }
    fn cell(
        &self,
        node: usize,
        _slot: usize,
        row: CellAt<'_>,
        col: CellAt<'_>,
    ) -> Result<f64, EvalError> {
        let part = |a: CellAt<'_>| match a {
            CellAt::Index(i) => u64::from(i),
            CellAt::Name(n) => hash(n),
        };
        value(part(row).wrapping_mul(31) ^ part(col) ^ node as u64)
    }
}

/// Parse and evaluate: `Ok(bits)`, or the error's message.
fn once(src: &str) -> Option<Result<u64, String>> {
    let e = Expr::parse(src).ok()?;
    Some(match e.eval(&Fake) {
        Ok(v) => Ok(v.to_bits()),
        Err(err) => Err(err.message(&e)),
    })
}

/// One input: the text of an expression.
pub fn run(data: &[u8]) {
    let src = String::from_utf8_lossy(data);
    let _ = python_refs(&src);
    let _ = name_digits(&src);
    assert_eq!(once(&src), once(&src), "the same result twice");
}

fuzz_target!(|data: &[u8]| run(data));
