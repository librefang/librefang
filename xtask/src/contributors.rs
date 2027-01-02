use crate::common::repo_root;
use chrono::{DateTime, Days, NaiveDate, Utc};
use clap::Parser;
use std::fs;
use std::path::Path;
use std::process::Command;

#[derive(Parser, Debug)]
pub struct ContributorsArgs {
    /// GitHub repository (owner/repo)
    #[arg(long, default_value = "librefang/librefang")]
    pub repo: String,

    /// Output path for contributors SVG
    #[arg(long, default_value = "web/public/assets/contributors.svg")]
    pub contributors_output: String,

    /// Output path for star history SVG
    #[arg(long, default_value = "web/public/assets/star-history.svg")]
    pub star_history_output: String,

    /// Only generate contributors SVG
    #[arg(long)]
    pub contributors_only: bool,

    /// Only generate star history SVG
    #[arg(long)]
    pub star_history_only: bool,

    /// Max number of contributors to display
    #[arg(long, default_value = "100")]
    pub max_contributors: usize,
}

fn gh_pages(endpoint: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let output = Command::new("gh")
        .args(["api", endpoint, "--paginate", "--slurp"])
        .args(["-H", "X-GitHub-Api-Version: 2026-03-10"])
        .output()?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("gh api failed: {}", err).into());
    }
    Ok(output.stdout)
}

fn download_avatar_as_data_uri(avatar_url: &str) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let url = format!("{}&s=96", avatar_url);
    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", "10", &url])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let b64 = STANDARD.encode(&output.stdout);
    let mime = if output.stdout.starts_with(b"\x89PNG") {
        "image/png"
    } else if output.stdout.starts_with(b"\xff\xd8") {
        "image/jpeg"
    } else if output.stdout.starts_with(b"GIF") {
        "image/gif"
    } else {
        "image/png"
    };
    Some(format!("data:{};base64,{}", mime, b64))
}

fn generate_contributors_svg(
    repo: &str,
    output: &str,
    max_count: usize,
    root: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("Fetching contributors for {}...", repo);
    let pages: Vec<Vec<serde_json::Value>> = serde_json::from_slice(&gh_pages(&format!(
        "repos/{repo}/contributors?per_page=100"
    ))?)?;
    let contributors: Vec<_> = pages
        .into_iter()
        .flatten()
        .filter(|c| c["type"].as_str() == Some("User"))
        .take(max_count)
        .collect();

    println!("  Found {} contributors", contributors.len());

    let columns = 12usize;
    let cell = 54usize;
    let avatar_r = 24usize;
    let pad_x = 3usize;
    let pad_y = 3usize;
    let count = contributors.len();
    let cols = count.min(columns);
    let rows = if cols > 0 { count.div_ceil(cols) } else { 1 };
    let width = pad_x * 2 + cols * cell;
    let height = pad_y * 2 + rows * cell;

    let mut svg = String::new();
    svg.push_str(&format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{}" height="{}" viewBox="0 0 {} {}">"#,
        width, height, width, height
    ));
    svg.push_str("\n  <defs>\n");
    for i in 0..count {
        svg.push_str(&format!(
            "    <clipPath id=\"clip-{}\"><circle cx=\"0\" cy=\"0\" r=\"{}\"/></clipPath>\n",
            i, avatar_r
        ));
    }
    svg.push_str("  </defs>\n");

    for (i, c) in contributors.iter().enumerate() {
        let col = i % cols;
        let row = i / cols;
        let cx = pad_x + col * cell + cell / 2;
        let cy = pad_y + row * cell + cell / 2;
        let login = c["login"].as_str().unwrap_or("?");
        let html_url = c["html_url"].as_str().unwrap_or("#");
        let avatar_url = c["avatar_url"].as_str().unwrap_or("");

        // Download avatar and embed as base64 data URI
        // (GitHub's CSP blocks external image loads inside SVGs)
        let avatar_src = match download_avatar_as_data_uri(avatar_url) {
            Some(data_uri) => data_uri,
            None => {
                eprintln!("  Warning: failed to download avatar for {}", login);
                format!("{}&s=96", avatar_url)
            }
        };

        svg.push_str(&format!(
            "  <a xlink:href=\"{}\" target=\"_blank\">\n",
            html_url
        ));
        svg.push_str(&format!("    <g transform=\"translate({},{})\">\n", cx, cy));
        svg.push_str(&format!(
            "      <image x=\"-{}\" y=\"-{}\" width=\"{}\" height=\"{}\" clip-path=\"url(#clip-{})\" xlink:href=\"{}\"/>\n",
            avatar_r, avatar_r, avatar_r * 2, avatar_r * 2, i, avatar_src
        ));
        svg.push_str(&format!(
            "      <circle cx=\"0\" cy=\"0\" r=\"{}\" fill=\"none\" stroke=\"#e1e4e8\" stroke-width=\"1\"/>\n",
            avatar_r
        ));
        svg.push_str(&format!("      <title>{}</title>\n", login));
        svg.push_str("    </g>\n");
        svg.push_str("  </a>\n");
    }

    svg.push_str("</svg>");

    let out_path = root.join(output);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&out_path, &svg)?;
    println!("  Wrote {}", out_path.display());
    Ok(())
}

#[derive(serde::Deserialize)]
struct StarWeek {
    week: i64,
    total: u64,
    days: [u64; 7],
}

fn star_history(
    repo: &str,
    today: NaiveDate,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, Box<dyn std::error::Error>>,
) -> Result<Vec<(NaiveDate, u64)>, Box<dyn std::error::Error>> {
    // GitHub exposes aggregate history to the workflow's read-only token.
    let data = fetch(&format!("repos/{repo}/stargazers/history?per_page=30"))?;
    let pages: Vec<Vec<StarWeek>> = serde_json::from_slice(&data)?;
    let mut series = Vec::new();
    let mut running = 0u64;

    // GitHub returns the newest weeks first across pages, but days run Sunday to Saturday.
    for week in pages.into_iter().flatten().rev() {
        let start = DateTime::from_timestamp(week.week, 0)
            .ok_or("invalid star history timestamp")?
            .date_naive();
        let before = running;
        for (offset, count) in week.days.into_iter().enumerate() {
            if count == 0 {
                continue;
            }
            let day = start
                .checked_add_days(Days::new(offset as u64))
                .ok_or("invalid star history date")?;
            running = running.checked_add(count).ok_or("star count overflow")?;
            series.push((day, running));
        }
        if running - before != week.total {
            return Err(format!("inconsistent star history total for week of {start}").into());
        }
    }
    if series.last().is_some_and(|(day, _)| *day < today) {
        series.push((today, running));
    }
    Ok(series)
}

fn generate_star_history_svg(
    repo: &str,
    output: &str,
    root: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("Fetching star history for {repo}...");
    let series = star_history(repo, Utc::now().date_naive(), gh_pages)?;
    let Some(&(_, max_stars)) = series.last() else {
        println!("  No stars found, skipping SVG generation");
        return Ok(());
    };
    println!("  Found {max_stars} stars");
    let total_points = series.len();

    // SVG dimensions
    let width = 800.0f64;
    let height = 320.0f64;
    let left = 84.0;
    let right = 28.0;
    let top = 104.0;
    let bottom = 46.0;
    let chart_w = width - left - right;
    let chart_h = height - top - bottom;

    let x_for = |idx: usize| -> f64 {
        if total_points <= 1 {
            left + chart_w / 2.0
        } else {
            left + (idx as f64 / (total_points - 1) as f64) * chart_w
        }
    };
    let y_for = |stars: u64| -> f64 {
        if max_stars == 0 {
            top + chart_h
        } else {
            top + chart_h - (stars as f64 / max_stars as f64) * chart_h
        }
    };

    let points: String = series
        .iter()
        .enumerate()
        .map(|(i, (_, s))| format!("{:.2},{:.2}", x_for(i), y_for(*s)))
        .collect::<Vec<_>>()
        .join(" ");

    let area_path: String = {
        let mut d = format!("M {:.2},{:.2}", left, top + chart_h);
        for (i, (_, s)) in series.iter().enumerate() {
            d.push_str(&format!(" L {:.2},{:.2}", x_for(i), y_for(*s)));
        }
        d.push_str(&format!(" L {:.2},{:.2} Z", width - right, top + chart_h));
        d
    };

    let first_date = &series[0].0;
    let last_date = &series[series.len() - 1].0;
    let now_str = chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();

    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img">
  <style>
    .bg {{ fill: #0f172a; }}
    .panel {{ fill: #111827; }}
    .grid {{ stroke: #243244; stroke-width: 1; }}
    .axis {{ stroke: #475569; stroke-width: 1.25; }}
    .line {{ fill: none; stroke: #22c55e; stroke-width: 3; stroke-linecap: round; stroke-linejoin: round; }}
    .area {{ fill: url(#areaGradient); }}
    .title {{ font: 700 22px ui-sans-serif, system-ui, sans-serif; fill: #f8fafc; }}
    .subtitle {{ font: 400 12px ui-sans-serif, system-ui, sans-serif; fill: #94a3b8; }}
    .axis-label {{ font: 400 11px ui-sans-serif, system-ui, sans-serif; fill: #94a3b8; }}
    .value {{ font: 700 28px ui-sans-serif, system-ui, sans-serif; fill: #f8fafc; }}
  </style>
  <defs>
    <linearGradient id="areaGradient" x1="0" x2="0" y1="0" y2="1">
      <stop offset="0%" stop-color="#22c55e" stop-opacity="0.35" />
      <stop offset="100%" stop-color="#22c55e" stop-opacity="0.02" />
    </linearGradient>
  </defs>
  <rect width="{width}" height="{height}" rx="18" class="bg" />
  <rect x="12" y="12" width="{w2}" height="{h2}" rx="14" class="panel" />
  <text x="30" y="52" class="title">Star History</text>
  <text x="30" y="74" class="subtitle">{repo}</text>
  <text x="{x_right}" y="52" class="value" text-anchor="end">{max_stars}</text>
  <text x="{x_right}" y="74" class="subtitle" text-anchor="end">Updated {now_str}</text>
  <line x1="{left}" y1="{y_bottom:.2}" x2="{x_end:.2}" y2="{y_bottom:.2}" class="axis" />
  <line x1="{left}" y1="{top:.2}" x2="{left}" y2="{y_bottom:.2}" class="axis" />
  <path d="{area_path}" class="area" />
  <polyline points="{points}" class="line" />
  <text x="{left}" y="{label_y}" class="axis-label" text-anchor="start">{first_date}</text>
  <text x="{x_end:.2}" y="{label_y}" class="axis-label" text-anchor="end">{last_date}</text>
  <text x="{y_label_x}" y="{y_0:.2}" class="axis-label" text-anchor="end">{max_stars}</text>
  <text x="{y_label_x}" y="{y_zero:.2}" class="axis-label" text-anchor="end">0</text>
</svg>"##,
        width = width,
        height = height,
        w2 = width - 24.0,
        h2 = height - 24.0,
        x_right = width - 30.0,
        x_end = width - right,
        y_bottom = top + chart_h,
        label_y = height - 14.0,
        y_label_x = left - 10.0,
        y_0 = y_for(max_stars) + 4.0,
        y_zero = y_for(0) + 4.0,
    );

    let out_path = root.join(output);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&out_path, &svg)?;
    println!("  Wrote {}", out_path.display());
    Ok(())
}

pub fn run(args: ContributorsArgs) -> Result<(), Box<dyn std::error::Error>> {
    let root = repo_root();
    let gen_all = !args.contributors_only && !args.star_history_only;

    if gen_all || args.contributors_only {
        generate_contributors_svg(
            &args.repo,
            &args.contributors_output,
            args.max_contributors,
            &root,
        )?;
    }

    if gen_all || args.star_history_only {
        generate_star_history_svg(&args.repo, &args.star_history_output, &root)?;
    }

    println!("\nDone.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn aggregates_weekly_pages_in_chronological_order() {
        let history = star_history("owner/project", date("2027-01-02"), |endpoint| {
            assert_eq!(
                endpoint,
                "repos/owner/project/stargazers/history?per_page=30"
            );
            Ok(br#"[
                [
                    {"week":1798329600,"total":4,"days":[1,0,0,0,0,3,0]},
                    {"week":1797724800,"total":0,"days":[0,0,0,0,0,0,0]}
                ],
                [{"week":1797120000,"total":2,"days":[0,2,0,0,0,0,0]}]
            ]"#
            .to_vec())
        })
        .unwrap();
        assert_eq!(
            history,
            [
                (date("2026-12-14"), 2),
                (date("2026-12-27"), 3),
                (date("2027-01-01"), 6),
                (date("2027-01-02"), 6),
            ]
        );
    }

    #[test]
    fn does_not_duplicate_today_for_a_partial_week() {
        let today = date("2027-01-01");
        let history = star_history("o/r", today, |_| {
            Ok(br#"[[{"week":1798329600,"total":5,"days":[0,0,0,0,0,5,0]}]]"#.to_vec())
        })
        .unwrap();
        assert_eq!(history, [(today, 5)]);
    }

    #[test]
    fn empty_history_has_no_points() {
        let history = star_history("o/r", date("2027-01-01"), |_| Ok(b"[[]]".to_vec())).unwrap();
        assert!(history.is_empty());
    }

    #[test]
    fn rejects_incomplete_or_inconsistent_weeks_in_later_pages() {
        for invalid in [
            r#"{"week":1797724800,"total":1,"days":[1]}"#,
            r#"{"week":1797724800,"total":2,"days":[1,0,0,0,0,0,0]}"#,
            r#"{"starred_at":"2026-12-22T00:00:00Z"}"#,
        ] {
            let data = format!(
                r#"[[{{"week":1798329600,"total":1,"days":[1,0,0,0,0,0,0]}}],[{invalid}]]"#
            );
            assert!(star_history("o/r", date("2027-01-01"), |_| Ok(data.into_bytes())).is_err());
        }
    }

    #[test]
    fn preserves_api_errors() {
        let error =
            star_history("o/r", date("2027-01-01"), |_| Err("HTTP 403".into())).unwrap_err();
        assert_eq!(error.to_string(), "HTTP 403");
    }
}
