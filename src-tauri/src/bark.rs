use crate::models::TransferItem;
use std::time::Duration;

pub fn notify_bark_async(bark_base_url: String, item: TransferItem, pull_url: String, is_en: bool) {
    let trimmed = bark_base_url.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() || (!trimmed.starts_with("https://") && !trimmed.starts_with("http://")) {
        return;
    }

    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };

        let title = if is_en {
            "AirBridge · From PC"
        } else {
            "隔空快传 · 来自电脑"
        };
        let body = if item.kind == "text" {
            item.text_preview
                .as_deref()
                .unwrap_or(&item.name)
                .chars()
                .take(120)
                .collect::<String>()
        } else {
            format!("{} ({})", item.name, human_size(item.size_bytes))
        };

        let mut payload = serde_json::json!({
            "title": title,
            "body": body,
            "group": "AirBridge",
            "url": pull_url,
        });
        if item.kind == "text" {
            if let Some(txt) = &item.text_preview {
                payload["automaticallyCopy"] = serde_json::json!("1");
                payload["copy"] = serde_json::json!(txt);
            }
        }

        let endpoint = if trimmed.ends_with("/push") {
            trimmed
        } else {
            // Bark supports POST to https://api.day.app/<device_key> with JSON body
            trimmed
        };
        let _ = client.post(&endpoint).json(&payload).send().await;
    });
}

fn human_size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b < 1024.0 {
        format!("{} B", bytes)
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", b / (1024.0 * 1024.0 * 1024.0))
    }
}
