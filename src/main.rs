use serde_json::{Value, json};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::{Command, exit};
use std::{env, fs, thread, time::Duration};

const REMOTE: &str = "origin";

fn glab_configs() -> Vec<PathBuf> {
    let mut dirs = vec![];
    if let Ok(d) = env::var("GLAB_CONFIG_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Ok(d) = env::var("XDG_CONFIG_HOME") {
        dirs.push(PathBuf::from(d).join("glab-cli"));
    }
    if let Ok(h) = env::var("HOME") {
        dirs.push(PathBuf::from(&h).join("Library/Application Support/glab-cli"));
        dirs.push(PathBuf::from(&h).join(".config/glab-cli"));
    }
    dirs.into_iter().map(|d| d.join("config.yml")).collect()
}

fn glab_host(host: &str) -> (String, Option<String>) {
    for path in glab_configs() {
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let Ok(cfg) = serde_yaml::from_str::<serde_yaml::Value>(&text) else { continue };
        let h = &cfg["hosts"][host];
        if h.is_mapping() {
            let get = |k: &str| h[k].as_str().filter(|s| !s.is_empty()).map(String::from);
            let api = format!(
                "{}://{}/api/v4",
                get("api_protocol").unwrap_or("https".into()),
                get("api_host").unwrap_or(host.into())
            );
            return (api, get("token"));
        }
    }
    (format!("https://{host}/api/v4"), None)
}

fn token_for(host: &str) -> Result<String, String> {
    if let Some(t) = env::var("GITLAB_TOKEN").ok().filter(|t| !t.is_empty()) {
        return Ok(t);
    }
    if let Some(t) = glab_host(host).1 {
        return Ok(t);
    }
    if !std::io::stdin().is_terminal() {
        return Err(format!("no token for {host}: run `glab auth login --hostname {host}` or set GITLAB_TOKEN"));
    }
    rpassword::prompt_password(format!("GitLab token for {host}: "))
        .map_err(|e| e.to_string())
        .map(|t| t.trim().to_string())
}

struct Gitlab {
    host: String,
    api: String,
    token: String,
    project: String,
}

impl Gitlab {
    fn call(&mut self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<ureq::Response, String> {
        let url = format!("{}/projects/{}{}", self.api, self.project.replace('/', "%2F"), path);
        let mut refreshed = false;
        let mut attempt = 0;
        loop {
            let mut req = ureq::request(method, &url).set("Authorization", &format!("Bearer {}", self.token));
            for (k, v) in query {
                req = req.query(k, v);
            }
            let res = match body {
                Some(b) => req.send_json(b),
                None => req.call(),
            };
            match res {
                Ok(r) => return Ok(r),
                Err(ureq::Error::Status(401, _)) if !refreshed => {
                    refreshed = true;
                    match glab_host(&self.host).1 {
                        Some(t) if t != self.token => self.token = t,
                        _ => return Err(format!("{method} {url}: 401 token rejected or expired; run any glab command (e.g. `glab api user`) to refresh it, or set GITLAB_TOKEN")),
                    }
                }
                Err(ureq::Error::Status(code, r)) => {
                    return Err(format!("{method} {url}: {code} {}", r.into_string().unwrap_or_default()));
                }
                Err(e) if attempt < 3 => {
                    attempt += 1;
                    eprintln!("retrying after: {e}");
                    thread::sleep(Duration::from_secs(5 * attempt));
                }
                Err(e) => return Err(format!("{method} {url}: {e}")),
            }
        }
    }

    fn get(&mut self, path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
        self.call("GET", path, query, None)?.into_json().map_err(|e| e.to_string())
    }

    fn get_all(&mut self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Value>, String> {
        let mut items = vec![];
        let mut page = "1".to_string();
        while !page.is_empty() {
            let mut q = query.to_vec();
            q.extend([("per_page", "100"), ("page", page.as_str())]);
            let res = self.call("GET", path, &q, None)?;
            let next = res.header("x-next-page").unwrap_or("").to_string();
            match res.into_json::<Value>().map_err(|e| e.to_string())? {
                Value::Array(a) => items.extend(a),
                other => return Err(format!("expected a list from {path}, got {other}")),
            }
            page = next;
        }
        Ok(items)
    }
}

fn ensure_mr(gl: &mut Gitlab, branch: &str, default: &str) -> Result<Value, String> {
    let open = gl.get("/merge_requests", &[("source_branch", branch), ("state", "opened")])?;
    if let Some(mr) = open.as_array().and_then(|a| a.first()) {
        println!("MR !{} {}", mr["iid"], mr["web_url"].as_str().unwrap_or(""));
        return Ok(mr.clone());
    }
    let title = git(&["log", "-1", "--format=%s"])?;
    let description = git(&["log", "-1", "--format=%b"])?;
    let body = json!({
        "source_branch": branch,
        "target_branch": default,
        "title": title,
        "description": description,
        "remove_source_branch": true,
    });
    let mr: Value = gl.call("POST", "/merge_requests", &[], Some(&body))?.into_json().map_err(|e| e.to_string())?;
    println!("Created MR !{} {}", mr["iid"], mr["web_url"].as_str().unwrap_or(""));
    Ok(mr)
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").args(args).output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn parse_remote(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let (host, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit('@').next()?;
            let host = if scheme.starts_with("http") { host } else { host.split(':').next()? };
            (host, path)
        }
        None => {
            let (userhost, path) = url.split_once(':')?;
            (userhost.rsplit('@').next()?, path)
        }
    };
    let path = path.trim_start_matches('/');
    (!host.is_empty() && path.contains('/')).then(|| (host.to_string(), path.to_string()))
}

fn sync(branch: &str) -> Result<(), String> {
    if !git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        return Err("uncommitted changes: commit or stash them first".into());
    }
    git(&["fetch", REMOTE])?;
    let upstream = format!("{REMOTE}/{branch}");
    let remote_ref = format!("refs/remotes/{upstream}");
    let remote_sha = git(&["rev-parse", "--verify", "--quiet", &remote_ref]).ok();
    if remote_sha.is_some() {
        if let Err(e) = git(&["rebase", &upstream]) {
            let _ = git(&["rebase", "--abort"]);
            return Err(format!("conflicts with {upstream}, rebase aborted\n{e}"));
        }
    }
    if remote_sha.as_deref() != Some(git(&["rev-parse", "HEAD"])?.as_str()) {
        git(&["push", "-u", REMOTE, branch])?;
        println!("Pushed {branch} to {REMOTE}");
    } else {
        println!("{branch} is in sync with {upstream}");
    }
    Ok(())
}

fn run() -> Result<i32, String> {
    let branch = git(&["symbolic-ref", "--short", "HEAD"]).map_err(|_| "not on a branch (detached HEAD)")?;
    let url = git(&["remote", "get-url", REMOTE])?;
    let (host, project) = parse_remote(&url).ok_or(format!("cannot parse remote url {url}"))?;
    let token = token_for(&host)?;
    let mut gl = Gitlab { api: glab_host(&host).0, host, token, project };
    let project = gl.get("", &[])?;
    let default = project["default_branch"].as_str().unwrap_or("main").to_string();
    if branch == default {
        return Err(format!("{branch} is the default branch; switch to a feature branch"));
    }
    sync(&branch)?;
    let _mr = ensure_mr(&mut gl, &branch, &default)?;
    Ok(0)
}

fn main() {
    match run() {
        Ok(code) => exit(code),
        Err(e) => {
            eprintln!("crusync: {e}");
            exit(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_remote;

    #[test]
    fn remotes() {
        let p = |u| parse_remote(u).map(|(h, p)| format!("{h} {p}"));
        assert_eq!(p("git@gitlab.com:a/b/c.git").as_deref(), Some("gitlab.com a/b/c"));
        assert_eq!(p("ssh://git@gitlab.x.io:2222/a/b.git").as_deref(), Some("gitlab.x.io a/b"));
        assert_eq!(p("https://gitlab.com/a/b/c").as_deref(), Some("gitlab.com a/b/c"));
        assert_eq!(p("https://oauth2:tok@gl.local:8443/g/p.git/").as_deref(), Some("gl.local:8443 g/p"));
        assert_eq!(p("nonsense"), None);
    }
}
