//! Jellyfin API client (blocking; called from worker threads).
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::time::Duration;

use crate::config;

pub struct Jellyfin {
    pub url: String,
    pub key: String,
    http: reqwest::blocking::Client,
}

impl Jellyfin {
    pub fn new() -> Jellyfin {
        let mut url = config::get("jellyfin_url").trim().trim_end_matches('/').to_string();
        if !url.is_empty() && !url.starts_with("http") {
            url = format!("http://{url}");
        }
        Jellyfin {
            url,
            key: config::get("jellyfin_api_key").trim().to_string(),
            http: reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(300)).build().expect("http client"),
        }
    }

    fn auth(&self) -> String {
        format!(
            "MediaBrowser Client=\"Captionarr\", Device=\"Captionarr\", DeviceId=\"captionarr\", Version=\"{}\", Token=\"{}\"",
            env!("CARGO_PKG_VERSION"),
            self.key
        )
    }

    fn unreachable(&self, e: reqwest::Error) -> anyhow::Error {
        if e.is_builder() {
            anyhow!("\"{}\" isn't a valid address for Jellyfin — check it in Settings", self.url)
        } else if e.is_timeout() {
            anyhow!("Jellyfin at {} took too long to answer", self.url)
        } else {
            anyhow!("can't reach Jellyfin at {} — is it running?", self.url)
        }
    }

    pub fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Value> {
        let r = self
            .http
            .get(format!("{}{}", self.url, path))
            .query(params)
            .header("Accept", "application/json")
            .header("Authorization", self.auth())
            .send()
            .map_err(|e| self.unreachable(e))?;
        let status = r.status();
        if matches!(status.as_u16(), 401 | 403) {
            return Err(anyhow!("Jellyfin refused the API key — check it in Settings"));
        }
        if !status.is_success() {
            return Err(anyhow!("Jellyfin answered {status} for {path}"));
        }
        r.json().map_err(|_| anyhow!("{} answered, but not like Jellyfin does — check the address in Settings", self.url))
    }

    pub fn post(&self, path: &str, params: &[(&str, String)]) -> Result<()> {
        let r = self
            .http
            .post(format!("{}{}", self.url, path))
            .query(params)
            .header("Authorization", self.auth())
            .timeout(Duration::from_secs(30))
            .send()
            .map_err(|e| self.unreachable(e))?;
        if !r.status().is_success() {
            return Err(anyhow!("Jellyfin answered {} for {path}", r.status()));
        }
        Ok(())
    }

    pub fn image(&self, item_id: &str) -> Result<Vec<u8>> {
        self.picture(item_id, "Primary", &[("maxHeight", "480"), ("quality", "85")])
    }

    pub fn picture(&self, item_id: &str, kind: &str, size: &[(&str, &str)]) -> Result<Vec<u8>> {
        let r = self
            .http
            .get(format!("{}/Items/{item_id}/Images/{kind}", self.url))
            .query(size)
            .header("Authorization", self.auth())
            .timeout(Duration::from_secs(30))
            .send()?;
        if !r.status().is_success() {
            return Err(anyhow!("no image"));
        }
        Ok(r.bytes()?.to_vec())
    }

    pub fn test(&self) -> Result<String> {
        let info = self.get("/System/Info", &[])?;
        Ok(format!(
            "Connected to {} (Jellyfin {})",
            info["ServerName"].as_str().unwrap_or("?"),
            info["Version"].as_str().unwrap_or("?")
        ))
    }

    /// Every item of an /Items query, fetched in pages (one huge request can come back cut short).
    pub fn all_items(&self, params: &[(&str, String)]) -> Result<(Vec<Value>, Option<u64>)> {
        const PAGE: usize = 1000;
        let mut out = vec![];
        let mut total: Option<u64> = None;
        loop {
            let mut p: Vec<(&str, String)> = params.to_vec();
            p.push(("StartIndex", out.len().to_string()));
            p.push(("Limit", PAGE.to_string()));
            p.push(("EnableTotalRecordCount", "true".into()));
            let d = self.get("/Items", &p)?;
            let batch = d["Items"].as_array().cloned().unwrap_or_default();
            let n = batch.len();
            out.extend(batch);
            if let Some(t) = d["TotalRecordCount"].as_u64() {
                total = Some(t);
            }
            let done = match total {
                Some(t) => out.len() as u64 >= t,
                None => n < PAGE,
            };
            if n == 0 || done || out.len() > 500_000 {
                break;
            }
        }
        Ok((out, total))
    }

    /// Item count only.
    pub fn count(&self, params: &[(&str, String)]) -> Option<u64> {
        let mut p = params.to_vec();
        p.push(("Limit", "0".into()));
        p.push(("EnableTotalRecordCount", "true".into()));
        self.get("/Items", &p).ok()?["TotalRecordCount"].as_u64()
    }

    /// (id, name) of the user to read the library as. Jellyfin 12 returns only part of the library to a bare
    /// API key; asked as a user that sees every library (an admin, preferably) it returns everything.
    pub fn library_user(&self) -> Option<(String, String)> {
        let users = self.get("/Users", &[]).ok()?;
        let rank = |u: &Value| -> u8 {
            let p = &u["Policy"];
            if p["IsDisabled"].as_bool() == Some(true) {
                return 9;
            }
            (if p["IsAdministrator"].as_bool() == Some(true) { 0 } else { 2 })
                + (if p["EnableAllFolders"].as_bool() == Some(true) { 0 } else { 1 })
        };
        let mut list: Vec<&Value> = users.as_array()?.iter().filter(|u| u["Id"].is_string()).collect();
        list.sort_by_key(|u| rank(u));
        let u = list.first().filter(|u| rank(u) < 9)?;
        Some((u["Id"].as_str()?.to_string(), u["Name"].as_str().unwrap_or("").to_string()))
    }
}
