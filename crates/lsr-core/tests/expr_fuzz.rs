//! Deterministic fuzzing of the expression language (`lsr_core::expr`).
//! Expressions come from project files, the clipboard and the agent, so
//! any text must parse to an expression or an error, and an expression
//! must evaluate to a number or an error: never a panic, a stack overflow
//! (each case runs on a 2 MiB stack, as the app's worker threads have) or
//! a hang, and the same input always gives the same result.
//!
//! Inputs: random token soup, grammar-aware generation (nested calls, deep
//! parentheses, long operator chains, references, conditionals), every
//! built-in function with every arity from 0 to 4 and past its limit with
//! extreme arguments, and byte damage to all of these.
//!
//! `LSR_FUZZ_ROUNDS` sets the number of cases; `LSR_FUZZ_SEED` the seed.

use std::sync::mpsc;
use std::time::Duration;

use lsr_core::expr::{
    CellAt, Env, EvalError, Expr, MAX_EXPR_LEN, MAX_EXPR_NESTING, NotNative, name_digits,
    python_refs,
};

const DEADLINE: Duration = Duration::from_secs(20);

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.next(items.len())]
    }
}

fn env_or(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// A deterministic engine: what it gives depends only on what is asked,
/// and `extreme` gives infinities, NaN and the largest numbers.
struct Fake {
    extreme: bool,
}

fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

const EXTREME: [f64; 8] = [
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::MAX,
    f64::MIN_POSITIVE,
    -0.0,
    9.223_372_036_854_776e18,
    u32::MAX as f64,
];

impl Fake {
    fn value(&self, key: u64) -> f64 {
        if self.extreme {
            EXTREME[(key % EXTREME.len() as u64) as usize]
        } else {
            (key % 1000) as f64 / 7.0 - 50.0
        }
    }
}

impl Env for Fake {
    fn time(&self) -> f64 {
        if self.extreme { f64::MAX } else { 2.5 }
    }
    fn frame(&self) -> f64 {
        if self.extreme { f64::INFINITY } else { 150.0 }
    }
    fn me_digits(&self) -> Option<f64> {
        (!self.extreme).then_some(3.0)
    }
    fn param(&self, node: usize, param: &str, index: Option<usize>) -> Result<f64, EvalError> {
        let key = hash(param) ^ node as u64 ^ index.map_or(0, |i| i as u64 + 1);
        match key % 5 {
            0 => Err(EvalError::NoParam(node)),
            1 => Err(EvalError::Index(node)),
            _ => Ok(self.value(key)),
        }
    }
    fn channel(&self, node: usize, channel: &str) -> Result<f64, EvalError> {
        let key = hash(channel) ^ node as u64;
        if key.is_multiple_of(4) {
            Err(EvalError::NoChannel(node))
        } else {
            Ok(self.value(key))
        }
    }
    fn cell(
        &self,
        node: usize,
        slot: usize,
        row: CellAt<'_>,
        col: CellAt<'_>,
    ) -> Result<f64, EvalError> {
        let part = |a: CellAt<'_>| match a {
            CellAt::Index(i) => u64::from(i),
            CellAt::Name(n) => hash(n),
        };
        let key = part(row).wrapping_mul(31) ^ part(col) ^ node as u64;
        match key % 6 {
            0 => Err(EvalError::NotDat(node)),
            1 => Err(EvalError::NoCell {
                slot,
                row: part(row) as u32,
                col: part(col) as u32,
            }),
            2 => Err(EvalError::NotNumber {
                slot,
                row: 0,
                col: 0,
            }),
            _ => Ok(self.value(key)),
        }
    }
}

const FUNCS: [&str; 28] = [
    "abs", "min", "max", "round", "int", "float", "bool", "pow", "sqrt", "exp", "log", "log2",
    "log10", "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "hypot", "degrees", "radians",
    "floor", "ceil", "trunc", "clamp", "lerp",
];

/// Literals and expressions for the most awkward numbers.
const NUMBERS: [&str; 22] = [
    "0",
    "1",
    "-1",
    "-0.0",
    "0.5",
    "1e308",
    "-1e308",
    "1e309",
    "-1e309",
    "(1e309 - 1e309)",
    "5e-324",
    "1e-400",
    "9223372036854775807",
    "-9223372036854775808",
    "18446744073709551616",
    "4294967295",
    "1_000_000",
    ".5",
    "5.",
    "2**1023",
    "2**1024",
    "2.675",
];

const WORDS: [&str; 28] = [
    "True",
    "False",
    "pi",
    "e",
    "tau",
    "time",
    "frame",
    "me",
    "digits",
    "op",
    "par",
    "if",
    "else",
    "and",
    "or",
    "not",
    "lambda",
    "import",
    "None",
    "x",
    "abs",
    "min",
    "round",
    "log",
    "clamp",
    "lerp",
    "iteration",
    "iterations",
];

const OPS: [&str; 30] = [
    "**", "//", "<=", ">=", "==", "!=", "+", "-", "*", "/", "%", "<", ">", "(", ")", "[", "]", ",",
    ".", "=", "!", "@", " ", "\t", "\n", "'", "\"", "\\", "é", "\u{0}",
];

fn soup(rng: &mut Rng) -> String {
    let n = 1 + rng.next(40);
    let mut s = String::new();
    for _ in 0..n {
        match rng.next(5) {
            0 => s += rng.pick(&NUMBERS),
            1 | 2 => s += rng.pick(&WORDS),
            3 => s += &format!("'{}'", rng.pick(&["a", "", "speed", "a b", "x'y"])),
            _ => s += rng.pick(&OPS),
        }
        if rng.next(2) == 0 {
            s.push(' ');
        }
    }
    s
}

/// A random expression in the grammar, `depth` levels at most.
fn gen_expr(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 {
        return match rng.next(6) {
            0 => rng
                .pick(&["time", "frame", "me.digits", "pi", "True", "iteration"])
                .to_owned(),
            1 => "op('a').par.size[1]".into(),
            _ => rng.pick(&NUMBERS).to_owned(),
        };
    }
    let d = depth - 1;
    match rng.next(12) {
        0 => format!("({})", gen_expr(rng, d)),
        1 => format!("{}{}", rng.pick(&["-", "+", "not "]), gen_expr(rng, d)),
        2 | 3 => format!(
            "{} {} {}",
            gen_expr(rng, d),
            rng.pick(&[
                "+", "-", "*", "/", "//", "%", "**", "and", "or", "<", "<=", "==", "!="
            ]),
            gen_expr(rng, d)
        ),
        4 => format!(
            "{} if {} else {}",
            gen_expr(rng, d),
            gen_expr(rng, d),
            gen_expr(rng, d)
        ),
        5 | 6 => {
            let f = rng.pick(&FUNCS);
            let n = [0, 1, 1, 2, 2, 3, 4, 64, 65][rng.next(9)];
            let args: Vec<String> = (0..n).map(|_| gen_expr(rng, d.min(1))).collect();
            format!("{f}({})", args.join(", "))
        }
        7 => format!(
            "op('{}').par.{}{}",
            rng.pick(&["a", "noise1", "b"]),
            rng.pick(&["scale", "size", "x"]),
            rng.pick(&[
                "", "[0]", "[3]", "[255]", "[256]", "[-1]", "[1.5]", "[1e309]"
            ])
        ),
        8 => format!(
            "op('{}')['{}']",
            rng.pick(&["a", "lfo1"]),
            rng.pick(&["chan1", "x", ""])
        ),
        9 => format!(
            "op('t')[{}, {}]",
            rng.pick(&[
                "'speed'",
                "0",
                "-1",
                "1.5",
                "1e309",
                "4294967295",
                "4294967296"
            ]),
            gen_expr(rng, d.min(1))
        ),
        10 => {
            let n = 1 + rng.next(8);
            let parts: Vec<String> = (0..n).map(|_| gen_expr(rng, 0)).collect();
            parts.join(rng.pick(&[" < ", " <= ", " + ", " * "]))
        }
        _ => gen_expr(rng, 0),
    }
}

/// Inputs at the length and nesting limits and past them.
fn extreme(rng: &mut Rng) -> String {
    let near = |rng: &mut Rng, limit: usize| [limit - 1, limit, limit + 1, limit * 4][rng.next(4)];
    match rng.next(8) {
        0 => {
            let n = near(rng, MAX_EXPR_NESTING);
            format!("{}1{}", "(".repeat(n), ")".repeat(n))
        }
        1 => {
            let n = near(rng, MAX_EXPR_NESTING);
            format!("{}1{}", "abs(".repeat(n), ")".repeat(n))
        }
        2 => {
            let n = near(rng, MAX_EXPR_NESTING);
            format!("{}1", rng.pick(&["-", "not ", "2**", "+"]).repeat(n))
        }
        3 => {
            let n = near(rng, 256);
            vec!["1"; n].join(rng.pick(&["+", "*", " and ", " or ", "<", "-"]))
        }
        // A literal as long as the limit allows, and one byte more.
        4 => {
            let n = near(rng, MAX_EXPR_LEN);
            "9".repeat(n)
        }
        5 => {
            let n = near(rng, MAX_EXPR_LEN) - 4;
            format!("op('{}').par.x", "a".repeat(n.saturating_sub(12)))
        }
        6 => {
            let n = near(rng, MAX_EXPR_NESTING);
            format!("{}1{}", "1 if (".repeat(n), ") else 0".repeat(n))
        }
        _ => {
            let n = near(rng, 64);
            format!("max({})", vec!["1e308"; n].join(", "))
        }
    }
}

fn damage(s: &str, rng: &mut Rng) -> String {
    let mut b = s.as_bytes().to_vec();
    for _ in 0..1 + rng.next(3) {
        if b.is_empty() {
            break;
        }
        let i = rng.next(b.len());
        match rng.next(4) {
            0 => b[i] = rng.next(256) as u8,
            1 => {
                b.remove(i);
            }
            2 => b.insert(i, b"()[],.'\"+-*/ 0e_"[rng.next(16)]),
            _ => b.truncate(i),
        }
    }
    String::from_utf8_lossy(&b).into_owned()
}

fn input(rng: &mut Rng) -> String {
    let base = match rng.next(10) {
        0..=2 => soup(rng),
        3..=6 => {
            let depth = 1 + rng.next(6);
            gen_expr(rng, depth)
        }
        7 => {
            let f = rng.pick(&FUNCS);
            let n = [0, 1, 2, 3, 4, 63, 64, 65][rng.next(8)];
            let args: Vec<&str> = (0..n).map(|_| rng.pick(&NUMBERS)).collect();
            format!("{f}({})", args.join(", "))
        }
        _ => extreme(rng),
    };
    if rng.next(4) == 0 {
        damage(&base, rng)
    } else {
        base
    }
}

/// What one evaluation gave, comparable bit for bit.
#[derive(Debug, PartialEq)]
enum Got {
    Value(u64),
    Error(EvalError, String),
}

#[derive(Debug, PartialEq)]
enum Outcome {
    NotNative(String),
    Evaluated(Vec<Got>),
}

fn run(src: &str) -> Outcome {
    // The scans the engine runs on any source must not panic either.
    let _ = python_refs(src);
    let _ = name_digits(src);
    let e = match Expr::parse(src) {
        Ok(e) => e,
        Err(NotNative(m)) => return Outcome::NotNative(m),
    };
    let _ = (e.refs(), e.uses_time(), e.uses_channels(), e.cell_count());
    let got = [false, true]
        .into_iter()
        .map(|extreme| match e.eval(&Fake { extreme }) {
            Ok(v) => Got::Value(v.to_bits()),
            Err(err) => Got::Error(err, err.message(&e)),
        })
        .collect();
    Outcome::Evaluated(got)
}

/// Parses and evaluates `src` twice on a 2 MiB stack within the deadline.
fn guarded(src: String) -> Result<(Outcome, Outcome), String> {
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let first = run(&src);
            let second = run(&src);
            let _ = tx.send((first, second));
        })
        .unwrap();
    match rx.recv_timeout(DEADLINE) {
        Ok(v) => {
            let _ = worker.join();
            Ok(v)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("still running after {DEADLINE:?}")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("panicked (message above)".into()),
    }
}

fn shown(s: &str) -> String {
    if s.len() <= 600 {
        return format!("{s:?}");
    }
    let mut end = 600;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{:?}… ({} bytes)", &s[..end], s.len())
}

#[test]
fn any_text_parses_and_evaluates_to_a_value_or_an_error_the_same_every_time() {
    let rounds = env_or("LSR_FUZZ_ROUNDS", 20_000);
    let seed = env_or("LSR_FUZZ_SEED", 0x5EED_E4B2_F022_2611);
    let mut rng = Rng(seed);
    let (mut native, mut values, mut errors) = (0, 0, 0);
    let started = std::time::Instant::now();
    for case in 0..rounds {
        let src = input(&mut rng);
        let what = format!("seed {seed:#x} case {case}");
        let (first, second) = guarded(src.clone())
            .unwrap_or_else(|e| panic!("{what}: {e}\n--- input ---\n{}", shown(&src)));
        assert_eq!(
            first,
            second,
            "{what}: two runs differ\n--- input ---\n{}",
            shown(&src)
        );
        if let Outcome::Evaluated(got) = &first {
            native += 1;
            for g in got {
                match g {
                    Got::Value(_) => values += 1,
                    Got::Error(..) => errors += 1,
                }
            }
        }
    }
    eprintln!(
        "{rounds} expressions in {:?}: {native} native ({values} values, {errors} errors)",
        started.elapsed()
    );
    assert!(native > rounds / 10, "the generator reaches the evaluator");
    assert!(native < rounds, "the damage is real");
}

/// Every built-in function with every arity from none to one past its
/// limit, and every pair of extreme arguments: a value or an error.
#[test]
fn every_builtin_takes_any_arity_and_extreme_arguments() {
    let args = [
        "0",
        "-0.0",
        "1",
        "-1",
        "0.5",
        "1e308",
        "-1e308",
        "1e309",
        "-1e309",
        "(1e309-1e309)",
        "5e-324",
        "9223372036854775807",
        "-9223372036854775808",
    ];
    let mut cases = Vec::new();
    for f in FUNCS {
        for n in 0..=4 {
            cases.push(format!("{f}({})", vec!["2"; n].join(", ")));
        }
        cases.push(format!("{f}({})", vec!["2"; 65].join(", ")));
        for a in args {
            for b in args {
                cases.push(format!("{f}({a})"));
                cases.push(format!("{f}({a}, {b})"));
                cases.push(format!("{f}({a}, {b}, {a})"));
            }
        }
    }
    // One thread for all: each case is small.
    let outcomes = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            cases
                .iter()
                .map(|c| (c.clone(), run(c), run(c)))
                .collect::<Vec<_>>()
        })
        .unwrap()
        .join()
        .unwrap();
    for (src, a, b) in &outcomes {
        assert_eq!(a, b, "{src}");
    }
    // Arity limits are honoured.
    for (src, _, _) in outcomes
        .iter()
        .filter(|(s, _, _)| s.matches(", ").count() == 64)
    {
        assert!(
            matches!(run(src), Outcome::NotNative(_)),
            "{src}: 65 arguments"
        );
    }
}
