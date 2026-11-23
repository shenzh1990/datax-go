// DataX transformers: substr, pad, replace, filter, digest
use crate::record::Column;
use anyhow::{bail, Result};
use regex::Regex;

pub fn apply_transform(
    col: Column,
    name: &str,
    params: &serde_json::Value,
) -> Result<Option<Column>> {
    match name {
        "dx_substr" => dx_substr(col, params),
        "dx_pad" => dx_pad(col, params),
        "dx_replace" => dx_replace(col, params),
        "dx_filter" => dx_filter(col, params),
        "dx_digest" => dx_digest(col, params),
        _ => bail!("Unsupported transformer: {}", name),
    }
}

fn dx_substr(col: Column, params: &serde_json::Value) -> Result<Option<Column>> {
    let s = col.as_string();
    let start = params["startIndex"].as_i64().unwrap_or(0) as usize;
    let len = params["length"].as_i64().unwrap_or(i64::MAX) as usize;

    if start > s.len() {
        bail!("startIndex {} exceeds string length {}", start, s.len());
    }

    let end = (start + len).min(s.len());
    Ok(Some(Column::String(s[start..end].to_string())))
}

fn dx_pad(col: Column, params: &serde_json::Value) -> Result<Option<Column>> {
    let mut s = col.as_string();
    let target_len = params["length"].as_i64().unwrap_or(0) as usize;
    let pad_char = params["padString"].as_str().unwrap_or(" ").chars().next().unwrap_or(' ');
    let pad_type = params["padType"].as_str().unwrap_or("r");

    if s.len() >= target_len {
        s.truncate(target_len);
    } else {
        let pad_count = target_len - s.len();
        let padding: String = std::iter::repeat(pad_char).take(pad_count).collect();
        if pad_type == "l" {
            s = format!("{}{}", padding, s);
        } else {
            s.push_str(&padding);
        }
    }

    Ok(Some(Column::String(s)))
}

fn dx_replace(col: Column, params: &serde_json::Value) -> Result<Option<Column>> {
    let s = col.as_string();
    let start = params["startIndex"].as_i64().unwrap_or(0) as usize;
    let len = params["length"].as_i64().unwrap_or(0) as usize;
    let replace = params["replaceString"].as_str().unwrap_or("");

    if start > s.len() {
        bail!("startIndex {} exceeds string length {}", start, s.len());
    }

    let end = (start + len).min(s.len());
    let result = format!("{}{}{}", &s[..start], replace, &s[end..]);
    Ok(Some(Column::String(result)))
}

fn dx_filter(col: Column, params: &serde_json::Value) -> Result<Option<Column>> {
    let code = params["code"].as_str().unwrap_or("");
    let value = params["value"].as_str().unwrap_or("");

    let matches = match code {
        "like" => {
            let re = Regex::new(value)?;
            re.is_match(&col.as_string())
        }
        "not like" => {
            let re = Regex::new(value)?;
            !re.is_match(&col.as_string())
        }
        "=" => col.as_string() == value,
        "!=" => col.as_string() != value,
        _ => false,
    };

    // Filter means drop if matches
    if matches {
        Ok(None) // Filtered out
    } else {
        Ok(Some(col))
    }
}

fn dx_digest(col: Column, params: &serde_json::Value) -> Result<Option<Column>> {
    use md5::{Digest as _, Md5};
    use sha1::{Digest as _, Sha1};
    use sha2::{Digest as _, Sha256};

    let s = col.as_string();
    let algo = params["algorithm"].as_str().unwrap_or("md5");
    let case = params["case"].as_str().unwrap_or("lower");

    let hash = match algo {
        "md5" => {
            let mut hasher = Md5::new();
            hasher.update(s.as_bytes());
            format!("{:x}", hasher.finalize())
        }
        "sha1" => {
            let mut hasher = Sha1::new();
            hasher.update(s.as_bytes());
            format!("{:x}", hasher.finalize())
        }
        "sha256" => {
            let mut hasher = Sha256::new();
            hasher.update(s.as_bytes());
            format!("{:x}", hasher.finalize())
        }
        _ => bail!("Unsupported hash algorithm: {}", algo),
    };

    let result = if case == "upper" {
        hash.to_uppercase()
    } else {
        hash
    };

    Ok(Some(Column::String(result)))
}
