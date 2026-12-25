//! JoyCode 积分额度查询（get_newpoint_ide）：套餐、已用/总积分、剩余与有效期文字。

use agent2api_wasm_sdk::{json, Error, Result, Value};
use std::collections::BTreeSet;

use crate::account;

/// 解析 “有效期至 2026年11月11日” / “2026-11-11” 为中国时区当天 23:59:59（UTC 15:59:59）的毫秒时间戳。
/// 这是套餐到期时间，不是额度重置时间，绝不写入 resetsAt。
pub fn expiry_until_ms(text: &str) -> Option<i64> {
    // 扫描 4 位年份数字串，再跳过非数字分隔符（如“年”或“-”）读取月、日。
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i + 4 <= n {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < n && b[i].is_ascii_digit() { i += 1; }
            if i - start != 4 { continue; }
            let Ok(year) = text[start..i].parse::<i64>() else { continue; };
            if !(2000..=9999).contains(&year) { continue; }

            let mut p = i;
            while p < n && !b[p].is_ascii_digit() { p += 1; }
            let mstart = p;
            while p < n && b[p].is_ascii_digit() { p += 1; }
            if mstart == p || p - mstart > 2 { continue; }
            let Ok(month) = text[mstart..p].parse::<i64>() else { continue; };

            let mut q = p;
            while q < n && !b[q].is_ascii_digit() { q += 1; }
            let dstart = q;
            while q < n && b[q].is_ascii_digit() { q += 1; }
            if dstart == q || q - dstart > 2 { continue; }
            let Ok(day) = text[dstart..q].parse::<i64>() else { continue; };

            if (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month) {
                let days = days_from_civil(year, month, day);
                return Some((days * 86_400 + 15 * 3_600 + 59 * 60 + 59) * 1_000);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn is_leap(y: i64) -> bool { (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 }

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n:.4}").trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

pub fn report_from_data(data: &Value) -> Result<Value> {
    let items = data["usageItems"].as_array().filter(|a| !a.is_empty())
        .ok_or_else(|| Error::http(502, "JoyCode 暂未返回额度数据（usageItems 为空）"))?;

    let mut windows = Vec::new();
    let mut credits = Vec::new();
    let mut badges = BTreeSet::new();
    let mut plan_expiries = Vec::new();
    let mut all_expiries = Vec::new();

    for item in items {
        let title = item["title"].as_str().filter(|s| !s.is_empty())
            .ok_or_else(|| Error::http(502, "JoyCode 额度条目缺少标题"))?;
        let (Some(used), Some(total), Some(remain), Some(pct)) = (
            item["used"].as_f64(), item["total"].as_f64(), item["remain"].as_f64(), item["usedPercent"].as_f64(),
        ) else {
            return Err(Error::http(502, "JoyCode 额度条目数值不完整，未当作零余额"));
        };
        let unit = item["unit"].as_str().filter(|u| !u.is_empty()).unwrap_or("积分");
        let expire_text = item["expireText"].as_str().unwrap_or("");
        let badge = item["badge"].as_str().unwrap_or("");
        if !badge.trim().is_empty() { badges.insert(badge.trim().to_string()); }
        let expires_ms = expiry_until_ms(expire_text);
        if let Some(ms) = expires_ms {
            all_expiries.push(ms);
            if !badge.trim().is_empty() { plan_expiries.push(ms); }
        }

        let mut window = json!({
            "label": title,
            "window": title,
            "key": title,
            "unit": unit,
            "amount": used,
            "remaining": remain,
            "limit": total,
            "usedPercent": pct,
            "remainingPercent": (100.0 - pct).clamp(0.0, 100.0),
            // 不同积分池适用范围可能重叠，且免费模型仍可用，不按 100% 锁死整账号。
            "aside": true,
            "detail": format!("{} / {} · 剩余 {}{}", fmt_num(used), fmt_num(total), fmt_num(remain), if expire_text.is_empty() { String::new() } else { format!(" · {expire_text}") }),
        });
        if let Some(ms) = expires_ms {
            window["expiresAt"] = json!(ms);
        }
        windows.push(window);
        credits.push(json!({
            "name": title,
            "total": total,
            "used": used,
            "remain": remain,
            "grantReason": if badge.is_empty() { Value::Null } else { json!(badge) },
        }));
    }

    let plan = badges.into_iter().collect::<Vec<_>>().join(" / ");
    let mut result = json!({
        "provider": "joycode",
        "unit": "积分",
        "windows": windows,
        "credits": credits,
    });
    if !plan.is_empty() {
        result["plan"] = json!(plan.clone());
        let expiries = if !plan_expiries.is_empty() { plan_expiries } else { all_expiries };
        if let Some(min_exp) = expiries.into_iter().min() {
            result["subscription"] = json!({ "planName": plan, "expiresAt": min_exp });
        }
    }
    Ok(result)
}

pub fn query() -> Result<Value> {
    let secret = account::current_secret()?;
    let data = agent2api_wasm_sdk::http::open_timeout(
        "POST",
        &crate::gateway::gateway_url("get_newpoint_ide"),
        crate::gateway::gateway_headers(&account::pt_key(&secret)?, &account::tenant_of(&secret), &account::login_type_of(&secret)),
        Some(&json!({})),
        15_000,
    ).and_then(|response| {
        let status = response.status;
        let bytes = response.bytes(4 * 1024 * 1024)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| Error::http(502, "JoyCode 额度查询未返回 JSON"))?;
        if crate::gateway::is_auth_failure(status, &value) {
            return Err(Error::http(401, "JoyCode 登录已失效，请重新登录该账号").with_code("joycode_auth_expired"));
        }
        if !(200..300).contains(&status) || crate::gateway::business_code(&value).is_some_and(|c| c != 0) {
            let msg = crate::gateway::error_message(&value).unwrap_or_else(|| format!("HTTP {status}"));
            return Err(Error::http(status.max(502), format!("JoyCode 额度查询失败：{msg}")));
        }
        Ok(value["data"].clone())
    })?;
    report_from_data(&data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_parses_chinese_date() {
        // 2026-11-11 15:59:59 UTC = 1794412799000（北京时间 23:59:59）
        let ms = expiry_until_ms("有效期至 2026年11月11日").unwrap();
        assert_eq!(ms, 1794412799000);
        assert_eq!(expiry_until_ms("有效期至 2026-02-30"), None);
        assert_eq!(expiry_until_ms("长期有效"), None);
    }
}
