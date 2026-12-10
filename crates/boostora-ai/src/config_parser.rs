//! Offline Config Parser (`.cfg`, `.ini`, `.xml`) & Recommendation Engine.

use chrono::Utc;
use boostora_common::ipc::{AiDiagnosticReport, AiRecommendation, RecommendationSeverity};
use boostora_common::profile::GameProfile;
use std::collections::HashMap;

/// Parses `.cfg` (Prism3D / Source `uset key "val"`), `.ini` (`Key=Value`), or `.xml` (`<Key value="val" />`)
/// into a lowercase-keyed map.
pub fn parse_game_config(content: &str, format_hint: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let fmt = format_hint.to_ascii_lowercase();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with("//")
            || (line.starts_with('[') && line.ends_with(']'))
        {
            continue;
        }

        if fmt == "xml" || (line.starts_with('<') && line.contains("value=")) {
            if let Some((k, v)) = parse_xml_kv_line(line) {
                map.insert(k.to_ascii_lowercase(), v);
            }
        } else if line.to_ascii_lowercase().starts_with("uset ") {
            // ETS2 / ATS format: `uset r_buffer_page_size "10"`
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let full_key = format!("uset {}", parts[1]).to_ascii_lowercase();
                let short_key = parts[1].to_ascii_lowercase();
                let val = parts[2..].join(" ").trim_matches('"').to_string();
                map.insert(full_key, val.clone());
                map.insert(short_key, val);
            }
        } else if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').to_string();
            if !key.is_empty() {
                map.insert(key, val);
            }
        }
    }

    map
}

fn parse_xml_kv_line(line: &str) -> Option<(String, String)> {
    // Matches `<GrassQuality value="2" />` or `<HighDetailStreamingWhileFlying value="true" />`
    let trimmed = line.trim_start_matches('<');
    let tag_end = trimmed.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
    let key = trimmed[..tag_end].trim();
    if key.is_empty() || key.starts_with('/') || key.starts_with('?') {
        return None;
    }
    let val_marker = "value=\"";
    let start = trimmed.find(val_marker)? + val_marker.len();
    let rest = &trimmed[start..];
    let end = rest.find('"')?;
    Some((key.to_string(), rest[..end].to_string()))
}

/// Evaluates a game configuration file against the profile's declarative tips and heuristics.
pub fn analyze_config_content(
    profile: &GameProfile,
    config_content: &str,
    engine_mode: &str,
) -> AiDiagnosticReport {
    let parsed = parse_game_config(config_content, &profile.config_analysis.config_format);
    let mut recommendations = Vec::new();

    for tip in &profile.config_analysis.tips {
        let lookup_key = tip.key.to_ascii_lowercase();
        let current = parsed.get(&lookup_key).cloned().or_else(|| {
            // Fallback for `uset foo` -> `foo`
            lookup_key
                .strip_prefix("uset ")
                .and_then(|short| parsed.get(short).cloned())
        });

        match current {
            Some(ref cur_val) if cur_val.eq_ignore_ascii_case(&tip.recommended_value) => {
                recommendations.push(AiRecommendation {
                    title: format!("{} is already optimized", tip.key),
                    severity: RecommendationSeverity::Info,
                    category: "Config".into(),
                    current_value: Some(cur_val.clone()),
                    recommended_value: Some(tip.recommended_value.clone()),
                    explanation: format!("Valor atual corresponde ao recomendado. {}", tip.reason),
                });
            }
            Some(cur_val) => {
                recommendations.push(AiRecommendation {
                    title: format!("Ajustar {}", tip.key),
                    severity: RecommendationSeverity::High,
                    category: "Config".into(),
                    current_value: Some(cur_val),
                    recommended_value: Some(tip.recommended_value.clone()),
                    explanation: tip.reason.clone(),
                });
            }
            None => {
                recommendations.push(AiRecommendation {
                    title: format!("Verificar {}", tip.key),
                    severity: RecommendationSeverity::Medium,
                    category: "Config".into(),
                    current_value: None,
                    recommended_value: Some(tip.recommended_value.clone()),
                    explanation: format!(
                        "Key not found in the loaded file. {}",
                        tip.reason
                    ),
                });
            }
        }
    }

    let actionable = recommendations
        .iter()
        .filter(|r| r.severity == RecommendationSeverity::High)
        .count();

    let summary = if actionable == 0 {
        format!(
            "Analysis complete for {} ({} parameters checked). The configuration is well aligned with the Boostora profile.",
            profile.meta.name,
            recommendations.len()
        )
    } else {
        format!(
            "Found {} high-impact optimizations for {} ({} parameters analyzed).",
            actionable,
            profile.meta.name,
            recommendations.len()
        )
    };

    AiDiagnosticReport {
        generated_at: Utc::now(),
        engine_mode: engine_mode.to_string(),
        target_game: profile.meta.name.clone(),
        summary,
        recommendations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ets2_cfg_and_detects_suboptimal_buffer() {
        let profile_toml = include_str!("../../../profiles/ets2.toml");
        let profile = GameProfile::from_toml_str(profile_toml).unwrap();
        let sample_cfg = r#"
# prism3d config
uset r_buffer_page_size "10"
uset t_averaging_window_length "20"
uset g_traffic "1.0"
uset r_ssao "2"
"#;
        let report = analyze_config_content(&profile, sample_cfg, "offline-heuristic");
        assert_eq!(report.target_game, "Euro Truck Simulator 2");
        let high_count = report
            .recommendations
            .iter()
            .filter(|r| r.severity == RecommendationSeverity::High)
            .count();
        assert_eq!(high_count, 3);
    }

    #[test]
    fn parses_rocket_league_ini() {
        let profile_toml = include_str!("../../../profiles/rocket_league.toml");
        let profile = GameProfile::from_toml_str(profile_toml).unwrap();
        let sample_ini = r#"
[SystemSettings]
AllowPerFrameSleep=True
OneFrameThreadLag=True
DynamicShadows=False
Bloom=False
"#;
        let report = analyze_config_content(&profile, sample_ini, "offline-heuristic");
        let high_count = report
            .recommendations
            .iter()
            .filter(|r| r.severity == RecommendationSeverity::High)
            .count();
        assert_eq!(high_count, 2);
    }
}
