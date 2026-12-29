use std::collections::BTreeMap;
use std::sync::Mutex;

const BUCKETS: [f64; 12] = [
    0.005, 0.025, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0,
];

#[derive(Default)]
struct Hist {
    sum: f64,
    count: u64,
    buckets: [u64; BUCKETS.len()],
}

#[derive(Default)]
struct Inner {
    meta: BTreeMap<String, (String, String)>,
    counters: BTreeMap<String, f64>,
    gauges: BTreeMap<String, f64>,
    hist: BTreeMap<String, Hist>,
}

pub struct Metrics {
    inner: Mutex<Inner>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
        }
    }

    fn key(name: &str, labels: &[(&str, String)]) -> String {
        if labels.is_empty() {
            return name.to_string();
        }
        let mut labels: Vec<_> = labels.iter().collect();
        labels.sort_by(|a, b| a.0.cmp(b.0));
        let inner = labels
            .iter()
            .map(|(k, v)| format!("{}=\"{}\"", k, escape(v)))
            .collect::<Vec<_>>()
            .join(",");
        format!("{name}{{{inner}}}")
    }

    fn note(inner: &mut Inner, name: &str, kind: &str, help: &str) {
        inner
            .meta
            .entry(name.to_string())
            .or_insert_with(|| (kind.to_string(), help.to_string()));
    }

    pub fn inc(&self, name: &str, labels: &[(&str, String)], help: &str) {
        let mut g = self.inner.lock().unwrap();
        Self::note(&mut g, name, "counter", help);
        *g.counters.entry(Self::key(name, labels)).or_insert(0.0) += 1.0;
    }

    pub fn gauge(&self, name: &str, value: f64, labels: &[(&str, String)], help: &str) {
        let mut g = self.inner.lock().unwrap();
        Self::note(&mut g, name, "gauge", help);
        g.gauges.insert(Self::key(name, labels), value);
    }

    pub fn observe(&self, name: &str, seconds: f64, help: &str) {
        let mut g = self.inner.lock().unwrap();
        Self::note(&mut g, name, "histogram", help);
        let h = g.hist.entry(name.to_string()).or_default();
        h.sum += seconds;
        h.count += 1;
        for (i, le) in BUCKETS.iter().enumerate() {
            if seconds <= *le {
                h.buckets[i] += 1;
            }
        }
    }

    pub fn render(&self) -> String {
        let g = self.inner.lock().unwrap();
        let mut out = Vec::new();
        for (name, (kind, help)) in &g.meta {
            out.push(format!("# HELP {name} {help}"));
            out.push(format!("# TYPE {name} {kind}"));
            if kind == "counter" {
                for (k, v) in &g.counters {
                    if k.split('{').next().unwrap_or(k) == name {
                        out.push(format!("{k} {}", num(*v)));
                    }
                }
            } else if kind == "gauge" {
                for (k, v) in &g.gauges {
                    if k.split('{').next().unwrap_or(k) == name {
                        out.push(format!("{k} {}", num(*v)));
                    }
                }
            } else {
                let h = g.hist.get(name).cloned().unwrap_or_default();
                for (i, le) in BUCKETS.iter().enumerate() {
                    out.push(format!(
                        "{name}_bucket{{le=\"{}\"}} {}",
                        num(*le),
                        h.buckets[i]
                    ));
                }
                out.push(format!("{name}_bucket{{le=\"+Inf\"}} {}", h.count));
                out.push(format!("{name}_sum {}", num(h.sum)));
                out.push(format!("{name}_count {}", h.count));
            }
        }
        out.join("\n") + "\n"
    }
}

impl Clone for Hist {
    fn clone(&self) -> Self {
        Self {
            sum: self.sum,
            count: self.count,
            buckets: self.buckets,
        }
    }
}

fn escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}
