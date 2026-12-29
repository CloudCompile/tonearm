use crate::config::Config;
use crate::util::now_secs;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub const FORMATS: &[(&str, &str, &str, u32)] = &[
    ("mp3", "libmp3lame", "mp3", 44100),
    ("ogg", "libvorbis", "ogg", 44100),
    ("opus", "libopus", "ogg", 48000),
    ("pcm", "", "", 44100),
];

#[derive(Clone)]
pub struct JoinState {
    pub elapsed_ms: Option<i64>,
    pub playing: bool,
    pub ts: f64,
}

struct Pipeline {
    fmt: String,
    bitrate: String,
    loudnorm: bool,
    started: bool,
    error: Option<String>,
    listeners: usize,
    sender: Option<tokio::sync::broadcast::Sender<Vec<u8>>>,
}

pub struct AudioManager {
    pub config: Config,
    playhead: Mutex<JoinState>,
    pipelines: Mutex<HashMap<String, Arc<Mutex<Pipeline>>>>,
}

type Rcv = tokio::sync::broadcast::Receiver<Vec<u8>>;

impl AudioManager {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            playhead: Mutex::new(JoinState {
                elapsed_ms: None,
                playing: false,
                ts: 0.0,
            }),
            pipelines: Mutex::new(HashMap::new()),
        }
    }

    pub fn note_playhead(&self, elapsed_ms: Option<i64>, playing: bool) {
        let mut p = self.playhead.lock().unwrap();
        p.elapsed_ms = elapsed_ms;
        p.playing = playing;
        p.ts = now_secs();
    }

    pub fn join_playhead(&self, max_age: f64) -> (Option<i64>, bool) {
        let p = self.playhead.lock().unwrap();
        (p.elapsed_ms, now_secs() - p.ts > max_age)
    }

    pub fn join_pad_ms(&self, join_pad: bool) -> i64 {
        if self.config.audio_join_pad && join_pad {
            2000
        } else {
            0
        }
    }

    pub fn status(&self) -> Value {
        let pipelines = self.pipelines.lock().unwrap();
        let list: Vec<Value> = pipelines
            .values()
            .map(|p| {
                let p = p.lock().unwrap();
                json!({
                    "format": p.fmt, "bitrate": p.bitrate, "loudnorm": p.loudnorm,
                    "listeners": p.listeners, "running": p.started
                })
            })
            .collect();
        let listeners: usize = pipelines
            .values()
            .map(|p| p.lock().unwrap().listeners)
            .sum();
        json!({
            "running": !pipelines.is_empty(),
            "listeners": listeners,
            "sink": self.config.audio_sink,
            "bitrate": self.config.audio_bitrate,
            "error": pipelines.values().find_map(|p| p.lock().unwrap().error.clone()),
            "pipelines": list
        })
    }

    pub async fn subscribe(
        self: &Arc<Self>,
        fmt: &str,
        bitrate: Option<String>,
        loudnorm: Option<bool>,
        join_pad: bool,
    ) -> Result<(Rcv, Value), String> {
        let spec = FORMATS
            .iter()
            .find(|(f, _, _, _)| *f == fmt)
            .ok_or_else(|| format!("unknown audio format {fmt:?}"))?;
        let bitrate = bitrate.unwrap_or_else(|| self.config.audio_bitrate.clone());
        valid_bitrate(&bitrate)?;
        let loudnorm = loudnorm.unwrap_or(self.config.audio_loudnorm);
        let key = format!("{fmt}:{bitrate}:{loudnorm}");
        let pipe = {
            let mut map = self.pipelines.lock().unwrap();
            map.entry(key.clone())
                .or_insert_with(|| {
                    Arc::new(Mutex::new(Pipeline {
                        fmt: fmt.to_string(),
                        bitrate: bitrate.clone(),
                        loudnorm,
                        started: false,
                        error: None,
                        listeners: 0,
                        sender: None,
                    }))
                })
                .clone()
        };
        let already_started = pipe.lock().unwrap().started;
        if !already_started {
            match self
                .start_pipeline(&key, spec.0, spec.1, spec.2, spec.3, &bitrate, loudnorm)
                .await
            {
                Ok(tx) => {
                    let mut p = pipe.lock().unwrap();
                    p.sender = Some(tx);
                    p.started = true;
                    p.error = None;
                }
                Err(e) => {
                    pipe.lock().unwrap().error = Some(e.clone());
                    return Err(e);
                }
            }
        }
        let mut p = pipe.lock().unwrap();
        p.listeners += 1;
        let rx = p.sender.as_ref().unwrap().subscribe();
        let (playhead_ms, stale) = self.join_playhead(10.0);
        let pad_ms = self.join_pad_ms(join_pad);
        let meta = json!({
            "pad_ms": pad_ms, "playhead_ms": playhead_ms, "stale": stale,
            "format": fmt, "bitrate": bitrate, "loudnorm": loudnorm
        });
        Ok((rx, meta))
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_pipeline(
        self: &Arc<Self>,
        key: &str,
        fmt: &str,
        codec: &str,
        muxer: &str,
        rate: u32,
        bitrate: &str,
        loudnorm: bool,
    ) -> Result<tokio::sync::broadcast::Sender<Vec<u8>>, String> {
        let sink = &self.config.audio_sink;
        let filter = if loudnorm {
            "-af loudnorm=I=-16:TP=-1.5:LRA=11 "
        } else {
            ""
        };
        let tail = if fmt == "pcm" {
            "-f s16le pipe:1".to_string()
        } else {
            format!("-c:a {codec} -b:a {bitrate} -ar {rate} -ac 2 -f {muxer} pipe:1")
        };
        let cmdline = format!(
            "parecord --device={sink}.monitor --format=s16le --rate=44100 --channels=2 --raw | ffmpeg -loglevel error -f s16le -ar 44100 -ac 2 -i - {filter}{tail}"
        );
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&cmdline)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                format!("audio streaming needs pulseaudio-utils (parecord) and ffmpeg on PATH: {e}")
            })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "audio pipeline has no stdout".to_string())?;
        let (tx, _) = tokio::sync::broadcast::channel::<Vec<u8>>(512);
        let tx2 = tx.clone();
        let key_s = key.to_string();
        let self2 = Arc::clone(self);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        let map = self2.pipelines.lock().unwrap();
                        if let Some(p) = map.get(&key_s) {
                            if let Ok(mut p) = p.lock() {
                                p.started = false;
                                p.error = Some("capture pipeline ended".into());
                            }
                        }
                        break;
                    }
                    Ok(n) => {
                        let _ = tx2.send(buf[..n].to_vec());
                    }
                }
            }
        });
        Ok(tx)
    }

    pub fn unsubscribe(&self, fmt: &str, bitrate: &str, loudnorm: bool) {
        let key = format!("{fmt}:{bitrate}:{loudnorm}");
        let mut map = self.pipelines.lock().unwrap();
        let remove = if let Some(p) = map.get(&key) {
            let mut p = p.lock().unwrap();
            p.listeners = p.listeners.saturating_sub(1);
            if p.listeners == 0 {
                p.started = false;
                p.sender = None;
                true
            } else {
                false
            }
        } else {
            false
        };
        if remove {
            map.remove(&key);
        }
    }

    pub fn shutdown(&self) {
        self.pipelines.lock().unwrap().clear();
    }
}

fn valid_bitrate(b: &str) -> Result<(), String> {
    let core = b.strip_suffix('k').unwrap_or(b);
    if core.len() >= 2 && core.len() <= 3 && core.chars().all(|c| c.is_ascii_digit()) {
        Ok(())
    } else {
        Err(format!("bad bitrate {b:?} — use e.g. 96k, 160k, 320k"))
    }
}
