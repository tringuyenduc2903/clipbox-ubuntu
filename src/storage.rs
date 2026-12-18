use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_ITEMS: usize = 10;

/// Rich-text MIME types we preserve alongside plain text.
pub const RICH_TEXT_MIMES: &[&str] = &[
    "text/html",
    "text/rtf",
    "application/rtf",
    "text/richtext",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipItem {
    pub id: u64,
    pub plain_text: String,
    /// Map of MIME type -> base64-encoded raw bytes (includes rich text formats like text/html, text/rtf).
    pub formats: BTreeMap<String, String>,
    pub has_formatting: bool,
    pub timestamp_secs: u64,
}

impl ClipItem {
    pub fn decoded_formats(&self) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for (mime, b64) in &self.formats {
            if let Ok(bytes) = BASE64.decode(b64) {
                out.insert(mime.clone(), bytes);
            }
        }
        out
    }

    pub fn format_badges(&self) -> Vec<&'static str> {
        let mut badges = Vec::new();
        if self.formats.contains_key("text/html") {
            badges.push("HTML");
        }
        if self.formats.contains_key("text/rtf")
            || self.formats.contains_key("application/rtf")
            || self.formats.contains_key("text/richtext")
        {
            badges.push("RTF");
        }
        badges
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClipHistory {
    next_id: u64,
    pub items: Vec<ClipItem>,
}

impl ClipHistory {
    pub fn storage_path() -> PathBuf {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var_os("HOME").unwrap_or_default();
                PathBuf::from(home).join(".local/share")
            });
        base.join("clipbox").join("history.json")
    }

    pub fn load() -> Self {
        let path = Self::storage_path();
        if let Ok(data) = fs::read_to_string(&path)
            && let Ok(mut hist) = serde_json::from_str::<ClipHistory>(&data)
        {
            hist.items.truncate(MAX_ITEMS);
            let max_seen = hist.items.iter().map(|i| i.id).max().unwrap_or(0);
            if hist.next_id <= max_seen {
                hist.next_id = max_seen + 1;
            }
            return hist;
        }
        Self {
            next_id: 1,
            items: Vec::new(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::storage_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, json)?;
        fs::rename(tmp, path)?;
        Ok(())
    }

    /// Push a new copied text item (with optional rich text formats).
    /// Returns true if history was modified.
    pub fn push(&mut self, plain_text: String, raw_formats: BTreeMap<String, Vec<u8>>) -> bool {
        if plain_text.is_empty() {
            return false;
        }

        let mut encoded_formats = BTreeMap::new();
        for (mime, bytes) in raw_formats {
            if !bytes.is_empty() {
                encoded_formats.insert(mime, BASE64.encode(bytes));
            }
        }

        let has_formatting = RICH_TEXT_MIMES
            .iter()
            .any(|m| encoded_formats.contains_key(*m));

        // Deduplicate: if identical plain_text + formats already exists, move it to top.
        if let Some(pos) = self
            .items
            .iter()
            .position(|item| item.plain_text == plain_text && item.formats == encoded_formats)
        {
            if pos == 0 {
                self.items[0].timestamp_secs = now_secs();
                return true;
            }
            let mut existing = self.items.remove(pos);
            existing.timestamp_secs = now_secs();
            self.items.insert(0, existing);
            return true;
        }

        let id = self.next_id.max(1);
        self.next_id = id + 1;

        let item = ClipItem {
            id,
            plain_text,
            formats: encoded_formats,
            has_formatting,
            timestamp_secs: now_secs(),
        };

        self.items.insert(0, item);
        if self.items.len() > MAX_ITEMS {
            self.items.truncate(MAX_ITEMS);
        }
        true
    }

    pub fn get(&self, id: u64) -> Option<ClipItem> {
        self.items.iter().find(|i| i.id == id).cloned()
    }

    pub fn delete(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        self.items.len() != before
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_max_10_and_evicts_oldest() {
        let mut hist = ClipHistory::default();
        for i in 1..=12 {
            hist.push(format!("item-{i}"), BTreeMap::new());
        }
        assert_eq!(hist.items.len(), 10);
        assert_eq!(hist.items[0].plain_text, "item-12");
        assert_eq!(hist.items[9].plain_text, "item-3");
    }

    #[test]
    fn preserves_rich_text_formats_and_deduplicates() {
        let mut hist = ClipHistory::default();
        let mut fmts = BTreeMap::new();
        fmts.insert("text/html".to_string(), b"<b>Xin chao</b>".to_vec());

        hist.push("Xin chao".to_string(), fmts.clone());
        hist.push("Plain".to_string(), BTreeMap::new());
        assert_eq!(hist.items.len(), 2);
        assert!(hist.items[1].has_formatting);
        assert_eq!(
            hist.items[1].decoded_formats().get("text/html").unwrap(),
            b"<b>Xin chao</b>"
        );

        // Copying the same formatted item moves it back to index 0
        hist.push("Xin chao".to_string(), fmts);
        assert_eq!(hist.items.len(), 2);
        assert_eq!(hist.items[0].plain_text, "Xin chao");
        assert!(hist.items[0].has_formatting);
    }

    #[test]
    fn ignores_empty_text() {
        let mut hist = ClipHistory::default();
        assert!(!hist.push(String::new(), BTreeMap::new()));
        assert!(hist.items.is_empty());
    }
}
