use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::SystemTime;

pub const ALLOWED_HOSTS: &[&str] = &[
    "remote.tail4c21bf.ts.net:10000",
    "remote.tail4c21bf.ts.net",
    "20.221.210.24",
];

pub struct SerialState {
    ops: Mutex<Vec<Value>>,
    results: Mutex<VecDeque<Value>>,
    console: Mutex<VecDeque<String>>,
}

impl Default for SerialState {
    fn default() -> Self {
        Self::new()
    }
}

impl SerialState {
    pub fn new() -> Self {
        Self {
            ops: Mutex::new(Vec::new()),
            results: Mutex::new(VecDeque::with_capacity(200)),
            console: Mutex::new(VecDeque::with_capacity(800)),
        }
    }

    pub fn push_op(&self, body: Value) -> Result<usize, String> {
        let Some(op) = body
            .get("op")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
        else {
            return Err("op required".into());
        };
        let mut obj = body.as_object().cloned().unwrap_or_default();
        obj.insert("queued_at".into(), json!(crate::util::now_secs()));
        obj.insert("op".into(), json!(op));
        let mut ops = self.ops.lock().unwrap();
        ops.push(Value::Object(obj));
        Ok(ops.len())
    }

    pub fn get_ops(&self, pop: bool, token: &str) -> Vec<Value> {
        let mut ops = self.ops.lock().unwrap();
        let matching: Vec<Value> = ops
            .iter()
            .filter(|op| {
                op.get("for")
                    .and_then(|x| x.as_str())
                    .map(|f| f.is_empty() || f == token)
                    .unwrap_or(true)
            })
            .cloned()
            .collect();
        if pop {
            ops.retain(|op| {
                let f = op.get("for").and_then(|x| x.as_str()).unwrap_or("");
                !(f.is_empty() || f == token)
            });
        }
        matching
    }

    pub fn push_result(&self, mut body: Value) -> usize {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("received_at".into(), json!(crate::util::now_secs()));
        }
        let mut results = self.results.lock().unwrap();
        if results.len() >= 200 {
            results.pop_front();
        }
        results.push_back(body);
        results.len()
    }

    pub fn results(&self, n: usize) -> Vec<Value> {
        let results = self.results.lock().unwrap();
        let n = n.min(results.len());
        results.iter().skip(results.len() - n).cloned().collect()
    }

    pub fn push_console(&self, line: impl Into<String>) {
        let mut c = self.console.lock().unwrap();
        if c.len() >= 800 {
            c.pop_front();
        }
        c.push_back(line.into());
    }

    pub fn console(&self, n: usize) -> Vec<String> {
        let c = self.console.lock().unwrap();
        let n = n.min(c.len());
        c.iter().skip(c.len() - n).cloned().collect()
    }
}

pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
