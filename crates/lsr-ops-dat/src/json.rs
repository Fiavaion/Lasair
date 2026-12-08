//! JSON: parses JSON (typed in, or from an input such as File In or Web
//! Client), picks a part of it with a JSON Pointer and gives it as a table
//! or as pretty text. Large input (a file from File In) is parsed on a
//! worker thread (CLAUDE.md rule 1); the cook only picks the result up.

use std::sync::{Arc, Condvar, Mutex};

use lsr_core::dat::{Dat, Table};
use lsr_core::registry::{OperatorSchema, ParamSchema};
use lsr_gpu::engine::{DatCtx, DatOp};
use serde_json::Value;

use crate::{dat_in, op_schema};

pub fn schema() -> OperatorSchema {
    op_schema(
        "json",
        "JSON",
        "Parses JSON from its input (File In, Web Client, Text) or, with nothing connected, from the JSON parameter; `Path` picks a part of it (a JSON Pointer such as `/items` or `/items/0/name`). As a table: an array of objects becomes a header row of their keys and a row per object, an array of arrays a row per array, an object a key/value row per member (keys in alphabetical order), and a single value one cell; strings are cells as they are, other values their JSON text. As text: the part pretty-printed (strings as they are).",
        vec![
            ParamSchema::string(
                "json",
                "JSON",
                "{\"subject\": \"a lighthouse\", \"style\": \"ink on paper\"}",
            )
            .multiline()
            .help("The JSON to parse when the input is not connected."),
            ParamSchema::string("path", "Path", "")
                .help("A JSON Pointer to the part to output (`/items/0`); empty: all of it."),
            ParamSchema::menu("output", "Output", &["table", "text"], "table")
                .help("A table (see above) or the part as text."),
        ],
        vec![dat_in("in", true)],
        300,
    )
}

/// A JSON value as one cell.
fn cell(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A JSON value as a table (see the schema summary).
pub(crate) fn to_table(v: &Value) -> Table {
    match v {
        Value::Array(items) if items.iter().all(Value::is_object) && !items.is_empty() => {
            let mut keys: Vec<&str> = Vec::new();
            for item in items {
                for k in item.as_object().into_iter().flat_map(|o| o.keys()) {
                    if !keys.contains(&k.as_str()) {
                        keys.push(k);
                    }
                }
            }
            let mut t = Table::new(keys.len());
            t.push_row(keys.iter().map(|k| (*k).to_owned()));
            for item in items {
                t.push_row(
                    keys.iter()
                        .map(|k| item.get(*k).map(cell).unwrap_or_default()),
                );
            }
            t
        }
        Value::Array(items) => Table::from_rows(items.iter().map(|item| match item {
            Value::Array(cells) => cells.iter().map(cell).collect::<Vec<_>>(),
            other => vec![cell(other)],
        })),
        Value::Object(members) => {
            Table::from_rows(members.iter().map(|(k, v)| vec![k.clone(), cell(v)]))
        }
        other => Table::from_rows([[cell(other)]]),
    }
}

/// Input text longer than this is parsed on the worker; shorter text (and
/// everything in an offline render) in the cook, where it takes well under
/// a millisecond.
const INLINE_BYTES: usize = 64 * 1024;

/// Parses `text` and gives the part at `path` as `output` (`table`/`text`).
fn convert(text: &str, path: &str, output: &str) -> Result<Dat, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let part = if path.is_empty() {
        &v
    } else {
        v.pointer(path)
            .ok_or_else(|| format!("`{path}` is not in the JSON"))?
    };
    Ok(match output {
        "text" => Dat::text(match part {
            Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).map_err(|e| e.to_string())?,
        }),
        _ => Dat::table(to_table(part)),
    })
}

/// What the worker parses: the input, the path and the output kind.
type Job = (Dat, String, String);

#[derive(Debug, Default)]
struct Slot {
    /// The newest job not yet started (an older one is replaced: latest
    /// wins) and its number.
    job: Option<(u64, Job)>,
    /// The result of the last job finished, with its number.
    done: Option<(u64, Result<Dat, String>)>,
    stop: bool,
}

#[derive(Debug, Default)]
struct Shared {
    slot: Mutex<Slot>,
    wake: Condvar,
}

/// Parses large input off the cook.
#[derive(Debug)]
struct Worker {
    shared: Arc<Shared>,
}

impl Worker {
    fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        std::thread::Builder::new()
            .name("lsr-json".into())
            .spawn(move || {
                loop {
                    let (n, (input, path, output)) = {
                        let mut slot = s.slot.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if slot.stop {
                                return;
                            }
                            if let Some(job) = slot.job.take() {
                                break job;
                            }
                            slot = s.wake.wait(slot).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let r = convert(&input.as_text(), &path, &output);
                    s.slot.lock().unwrap_or_else(|e| e.into_inner()).done = Some((n, r));
                }
            })
            .expect("spawning a thread");
        Self { shared }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop = true;
        self.shared.wake.notify_all();
    }
}

#[derive(Debug, Default)]
struct JsonOp {
    worker: Option<Worker>,
    /// The number of the last job sent (or value parsed in the cook).
    sent: u64,
    /// The number of the value shown: results older than it are dropped,
    /// newer ones shown even while a still newer job runs.
    shown: u64,
    /// What the last job was for, so it is sent once.
    job: Option<Job>,
    /// Waiting for the worker.
    waiting: bool,
    /// The last job's error.
    error: Option<String>,
}

impl JsonOp {
    /// The cook parsed a value itself: anything on the worker is older.
    fn settle(&mut self) {
        self.sent += 1;
        self.shown = self.sent;
        self.job = None;
        self.waiting = false;
        self.error = None;
    }
}

impl DatOp for JsonOp {
    fn cook(&mut self, ctx: &mut DatCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let path = p.str("path").trim();
        let output = p.str("output");
        let input = match ctx.inputs.get(0) {
            None => {
                self.settle();
                ctx.output.replace(convert(p.str("json"), path, output)?);
                return Ok(());
            }
            Some(input) => input,
        };
        let small = input.is_text() && input.as_text().len() <= INLINE_BYTES;
        if small || p.mode().is_offline() {
            self.settle();
            let text = input.as_text();
            // Nothing yet (a file still loading): empty, not an error.
            if text.trim().is_empty() {
                ctx.output.replace(Dat::table(Table::new(0)));
                return Ok(());
            }
            ctx.output.replace(convert(&text, path, output)?);
            return Ok(());
        }
        let same = self
            .job
            .as_ref()
            .is_some_and(|(d, pa, o)| Dat::ptr_eq(d, input) && pa == path && o == output);
        if !same {
            // The value shown stays until a newer result is finished.
            self.sent += 1;
            let job = (input.clone(), path.to_owned(), output.to_owned());
            self.job = Some(job.clone());
            self.waiting = true;
            let worker = self.worker.get_or_insert_with(Worker::start);
            worker
                .shared
                .slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .job = Some((self.sent, job));
            worker.shared.wake.notify_all();
        }
        if self.waiting
            && let Some(worker) = &self.worker
            && let Ok(mut slot) = worker.shared.slot.try_lock()
            && let Some((n, r)) = slot.done.take()
            && n > self.shown
        {
            self.shown = n;
            self.waiting = n < self.sent;
            match r {
                Ok(dat) => {
                    ctx.output.replace(dat);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        ctx.cook_again = self.waiting;
        match &self.error {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

pub fn create() -> Box<dyn DatOp> {
    Box::<JsonOp>::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Harness;
    use serde_json::json;

    #[test]
    fn json_shapes_become_tables() {
        let t = to_table(&json!([{"a": 1, "b": "x"}, {"b": "y", "c": null}]));
        assert_eq!(t.row(0).unwrap(), ["a", "b", "c"]);
        assert_eq!(t.row(1).unwrap(), ["1", "x", ""]);
        assert_eq!(t.row(2).unwrap(), ["", "y", ""]);
        let t = to_table(&json!([[1, 2], [3], "z"]));
        assert_eq!(t.row(1).unwrap(), ["3", ""]);
        assert_eq!(t.row(2).unwrap(), ["z", ""]);
        let t = to_table(&json!({"k": {"n": true}}));
        assert_eq!(t.row(0).unwrap(), ["k", "{\"n\":true}"]);
        assert_eq!(to_table(&json!(2.5)).cell(0, 0), Some("2.5"));
        assert_eq!(to_table(&json!([])).rows(), 0);
    }

    #[test]
    fn the_input_wins_and_paths_pick_parts() {
        let mut h = Harness::new(schema());
        let mut op = create();
        h.cook(op.as_mut()).unwrap();
        // Object members come in key order.
        assert_eq!(h.out.cell(0, 0), Some("style"));
        h.input(
            0,
            Some(Dat::text(r#"{"items": [{"name": "a"}, {"name": "b"}]}"#)),
        )
        .set("path", json!("/items/1/name"))
        .set("output", json!("text"));
        h.cook(op.as_mut()).unwrap();
        assert_eq!(h.text(), "b");
        h.set("path", json!("/items")).set("output", json!("table"));
        h.cook(op.as_mut()).unwrap();
        assert_eq!(h.out.cell(2, 0), Some("b"));
        h.set("path", json!("/nope"));
        let e = h.cook(op.as_mut()).unwrap_err();
        assert!(e.contains("/nope"), "{e}");
        // The last good value stays.
        assert_eq!(h.out.cell(2, 0), Some("b"));
        h.input(0, Some(Dat::text(" ")));
        h.cook(op.as_mut()).unwrap();
        assert_eq!(h.out.rows(), 0, "empty input: empty table");
        h.input(0, Some(Dat::text("{oops")));
        assert!(h.cook(op.as_mut()).unwrap_err().starts_with("not JSON"));
    }

    /// A large JSON text, with `n` items.
    fn big(n: usize, name: &str) -> Dat {
        let items: Vec<Value> = (0..n)
            .map(|i| json!({"name": format!("{name}{i}"), "i": i}))
            .collect();
        Dat::text(json!({ "items": items }).to_string())
    }

    #[test]
    fn large_input_is_parsed_on_the_worker_latest_wins() {
        let mut h = Harness::new(schema());
        let mut op = create();
        let a = big(20_000, "a");
        assert!(a.as_text().len() > INLINE_BYTES);
        h.input(0, Some(a)).set("path", json!("/items"));
        // The cook hands it over and asks to cook again; it does not parse.
        assert!(h.cook(op.as_mut()).unwrap(), "cooks again for the result");
        // A newer value replaces it before the first is picked up.
        h.input(0, Some(big(20_000, "b")));
        h.settle(op.as_mut(), 5000).unwrap();
        assert_eq!(h.out.rows(), 20_001);
        assert_eq!(h.out.cell(20_000, 1), Some("b19999"));
        // Errors from the worker are reported, and stay while nothing changes.
        h.input(0, Some(Dat::text(format!("[{}", " 1,".repeat(30_000)))));
        let mut err = None;
        for _ in 0..5000 {
            match h.cook(op.as_mut()) {
                Err(e) => {
                    err = Some(e);
                    break;
                }
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
        assert!(err.unwrap().starts_with("not JSON"));
        assert!(h.cook(op.as_mut()).is_err());
        assert_eq!(
            h.out.cell(20_000, 1),
            Some("b19999"),
            "the last good value stays"
        );
        // Input that changes on every cook still shows the newest result
        // finished, errors too.
        let mut shown = None;
        for i in 0..5000 {
            h.input(0, Some(big(20_000, &format!("v{i}_"))));
            let _ = h.cook(op.as_mut());
            if let Some(name) = h.out.cell(1, 1).filter(|n| n.starts_with('v')) {
                shown = Some(name.to_owned());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(shown.is_some(), "an input changing every cook never showed");
        let mut failed = false;
        for i in 0..5000 {
            h.input(0, Some(Dat::text(format!("[{i}{}", ", 1".repeat(30_000)))));
            if h.cook(op.as_mut()).is_err() {
                failed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(failed, "an error changing every cook never showed");
        // Small input again: parsed in the cook, as before.
        h.input(0, Some(Dat::text(r#"{"items": [{"name": "c"}]}"#)));
        assert!(!h.cook(op.as_mut()).unwrap());
        assert_eq!(h.out.cell(1, 0), Some("c"));
    }
}
