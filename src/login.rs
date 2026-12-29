use crate::browser::Browser;
use crate::config::Config;
use crate::metrics::Metrics;
use std::sync::Arc;
use std::time::Duration;

pub async fn run() -> i32 {
    let mut config = Config::from_env();
    config.headless = false;
    config.auto_chrome = true;
    let browser = Arc::new(Browser::new(config.clone(), Arc::new(Metrics::new())));
    println!(
        "Opening Chrome with profile {}. Sign in to Apple Music in that window; this command exits once MusicKit is authorized.",
        config.profile_dir.display()
    );
    let mut waited = 0u64;
    loop {
        match browser.wait_ready(10).await {
            Ok(()) => {
                println!("Apple Music session is authorized.");
                return 0;
            }
            Err(e) => {
                waited += 10;
                if waited % 30 == 0 {
                    println!("Still waiting for MusicKit sign-in ({e}).");
                }
                if waited >= 300 {
                    eprintln!("Timed out waiting for sign-in. Make sure the Chrome window shows music.apple.com and you completed sign-in.");
                    return 1;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
