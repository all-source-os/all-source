//! Deterministic checks: status, redirects, robots directives, sitemap,
//! canonical. Everything fetched is saved under `raw/` so the headless run
//! reads files instead of re-fetching, and so a finding can be re-checked by
//! hand from the same bytes.

use std::path::Path;

use anyhow::{Context, Result};

use super::{Check, Expect, Severity, Site, Status};
use crate::sources::render::extract_attr;

pub struct Fetched {
    pub status: u16,
    pub location: Option<String>,
    pub x_robots: Option<String>,
    pub body: String,
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<Fetched> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url} failed"))?;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let status = response.status().as_u16();
    let location = header("location");
    let x_robots = header("x-robots-tag");
    let body = response.text().await.unwrap_or_default();
    Ok(Fetched {
        status,
        location,
        x_robots,
        body,
    })
}

fn save(raw_dir: &Path, name: &str, url: &str, fetched: &Fetched) -> Result<String> {
    let path = raw_dir.join(name);
    let header = format!(
        "url: {url}\nstatus: {}\nlocation: {}\nx-robots-tag: {}\n\n",
        fetched.status,
        fetched.location.as_deref().unwrap_or("-"),
        fetched.x_robots.as_deref().unwrap_or("-"),
    );
    std::fs::write(&path, header + &fetched.body)
        .with_context(|| format!("writing {} failed", path.display()))?;
    Ok(format!("raw/{name}"))
}

fn slug(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        "root".to_owned()
    } else {
        trimmed.replace('/', "_")
    }
}

/// The `robots` directives a page carries, header and meta combined.
pub fn noindex(fetched: &Fetched) -> bool {
    let meta = extract_attr(&fetched.body, "name=\"robots\"", "content=\"");
    [fetched.x_robots.as_deref(), meta.as_deref()]
        .into_iter()
        .flatten()
        .any(|value| value.to_ascii_lowercase().contains("noindex"))
}

/// True when the `User-agent: *` group carries a bare `Disallow: /`.
pub fn disallows_all(robots_txt: &str) -> bool {
    let mut in_star_group = false;
    let mut last_was_agent = false;
    for line in robots_txt.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if key == "user-agent" {
            if !last_was_agent {
                in_star_group = false;
            }
            in_star_group |= value == "*";
            last_was_agent = true;
            continue;
        }
        last_was_agent = false;
        if in_star_group && key == "disallow" && value == "/" {
            return true;
        }
    }
    false
}

pub fn sitemap_locs(xml: &str) -> usize {
    xml.matches("<loc>").count()
}

/// Runs every check for `site`, saving what it fetched under `site_dir/raw`.
pub async fn run(site: &Site, site_dir: &Path) -> Result<Vec<Check>> {
    let raw_dir = site_dir.join("raw");
    std::fs::create_dir_all(&raw_dir)
        .with_context(|| format!("creating {} failed", raw_dir.display()))?;

    let build = |policy| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .user_agent("allsource-seo-evidence/0.1")
            .redirect(policy)
            .build()
    };
    let first_hop = build(reqwest::redirect::Policy::none())?;
    let follow = build(reqwest::redirect::Policy::limited(5))?;

    let origin = site.origin();
    let root_url = format!("{origin}/");
    let root = fetch(&first_hop, &root_url).await?;
    let root_src = save(&raw_dir, "root.first-hop.txt", &root_url, &root)?;

    let robots_url = format!("{origin}/robots.txt");
    let robots = fetch(&follow, &robots_url).await?;
    let robots_src = save(&raw_dir, "robots.txt", &robots_url, &robots)?;
    let robots_blocks_all = robots.status == 200 && disallows_all(&robots.body);

    let mut checks = Vec::new();
    match site.expect {
        Expect::Indexable => {
            checks.push(if robots_blocks_all {
                Check::new(
                    "robots_disallow_all",
                    Status::Fail,
                    Severity::Critical,
                    "User-agent: * carries Disallow: /",
                    &robots_src,
                )
            } else {
                Check::new(
                    "robots_disallow_all",
                    Status::Pass,
                    Severity::Critical,
                    format!("robots.txt status {}", robots.status),
                    &robots_src,
                )
            });

            let sitemap_url = format!("{origin}/sitemap.xml");
            let sitemap = fetch(&follow, &sitemap_url).await?;
            let sitemap_src = save(&raw_dir, "sitemap.xml", &sitemap_url, &sitemap)?;
            let locs = sitemap_locs(&sitemap.body);
            checks.push(Check::new(
                "sitemap_reachable",
                if sitemap.status == 200 && locs > 0 {
                    Status::Pass
                } else {
                    Status::Fail
                },
                Severity::High,
                format!("status {}, {locs} <loc> entries", sitemap.status),
                sitemap_src,
            ));

            let mut paths = vec!["/".to_owned()];
            paths.extend(site.pages.iter().filter(|p| p.as_str() != "/").cloned());
            for path in paths {
                let url = format!("{origin}{path}");
                let page = fetch(&follow, &url).await?;
                let src = save(&raw_dir, &format!("page.{}.html", slug(&path)), &url, &page)?;
                let severity = if path == "/" {
                    Severity::Critical
                } else {
                    Severity::High
                };
                checks.push(Check::new(
                    &format!("status:{path}"),
                    if page.status == 200 {
                        Status::Pass
                    } else {
                        Status::Fail
                    },
                    severity,
                    format!("status {}", page.status),
                    &src,
                ));
                checks.push(Check::new(
                    &format!("noindex:{path}"),
                    if noindex(&page) {
                        Status::Fail
                    } else {
                        Status::Pass
                    },
                    severity,
                    format!("x-robots-tag {:?}", page.x_robots),
                    &src,
                ));
                let canonical = extract_attr(&page.body, "rel=\"canonical\"", "href=\"");
                let on_host = canonical
                    .as_deref()
                    .is_some_and(|c| c.starts_with(&origin));
                checks.push(Check::new(
                    &format!("canonical:{path}"),
                    if on_host { Status::Pass } else { Status::Warn },
                    Severity::Medium,
                    format!("canonical {canonical:?}"),
                    &src,
                ));
            }
            checks.extend(super::gsc::run(site, &raw_dir).await);
        }
        Expect::Redirect => {
            let target = site.redirect_to.as_deref().unwrap_or_default();
            let permanent = matches!(root.status, 301 | 308);
            let lands = root.location.as_deref() == Some(target);
            let (status, severity) = match (permanent, lands) {
                (true, true) => (Status::Pass, Severity::High),
                (false, true) => (Status::Fail, Severity::Medium),
                _ if root.status == 200 => (Status::Fail, Severity::Critical),
                _ => (Status::Fail, Severity::High),
            };
            checks.push(Check::new(
                "permanent_redirect",
                status,
                severity,
                format!(
                    "status {} location {:?}, want 301/308 to {target}",
                    root.status, root.location
                ),
                &root_src,
            ));
        }
        Expect::Private => {
            let landing = fetch(&follow, &root_url).await?;
            let landing_src = save(&raw_dir, "root.followed.txt", &root_url, &landing)?;
            let indexable_html = landing.status == 200
                && landing.body.contains("<html")
                && !noindex(&landing)
                && !robots_blocks_all;
            checks.push(Check::new(
                "private_not_indexable",
                if indexable_html {
                    Status::Warn
                } else {
                    Status::Pass
                },
                Severity::Medium,
                format!(
                    "first hop {}, landing {}, noindex {}, robots disallow-all {}",
                    root.status,
                    landing.status,
                    noindex(&landing),
                    robots_blocks_all
                ),
                landing_src,
            ));
        }
    }
    Ok(checks)
}
