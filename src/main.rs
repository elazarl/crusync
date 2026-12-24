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

fn parse_glab(text: &str, host: &str) -> Result<Option<(String, Option<String>)>, String> {
    let text = text.replace(": !!null ", ": ");
    let cfg: serde_yaml::Value = serde_yaml::from_str(&text).map_err(|e| e.to_string())?;
    let h = &cfg["hosts"][host];
    if !h.is_mapping() {
        return Ok(None);
    }
    let get = |k: &str| h[k].as_str().filter(|s| !s.is_empty()).map(String::from);
    let api = format!(
        "{}://{}/api/v4",
        get("api_protocol").unwrap_or("https".into()),
        get("api_host").unwrap_or(host.into())
    );
    Ok(Some((api, get("token"))))
}

fn glab_host(host: &str) -> Result<(String, Option<String>), String> {
    for path in glab_configs() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(found) =
            parse_glab(&text, host).map_err(|e| format!("{}: {e}", path.display()))?
        {
            return Ok(found);
        }
    }
    Ok((format!("https://{host}/api/v4"), None))
}

fn token_for(host: &str) -> Result<String, String> {
    if let Some(t) = env::var("GITLAB_TOKEN").ok().filter(|t| !t.is_empty()) {
        return Ok(t);
    }
    if let Some(t) = glab_host(host)?.1 {
        return Ok(t);
    }
    let install = if Command::new("glab").arg("--version").output().is_ok() {
        ""
    } else {
        "  1. Install glab: `brew install glab` (other platforms: https://gitlab.com/gitlab-org/cli#installation)\n"
    };
    let help = format!(
        "No GitLab token found for {host}.\n\
         To create one with glab:\n\
         {install}  {}. Run `glab auth login --hostname {host}` and log in through the browser\n\
         Or create a personal access token with the `api` scope at https://{host}/-/user_settings/personal_access_tokens\n\
         and export it as GITLAB_TOKEN.",
        if install.is_empty() { 1 } else { 2 }
    );
    if !std::io::stdin().is_terminal() {
        return Err(help);
    }
    eprintln!("{help}\n");
    rpassword::prompt_password(format!("Or paste a GitLab token for {host} now: "))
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
    fn call(
        &mut self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<ureq::Response, String> {
        let url = format!(
            "{}/projects/{}{}",
            self.api,
            self.project.replace('/', "%2F"),
            path
        );
        let mut refreshed = false;
        let mut attempt = 0;
        loop {
            let mut req =
                ureq::request(method, &url).set("Authorization", &format!("Bearer {}", self.token));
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
                    match glab_host(&self.host).ok().and_then(|h| h.1) {
                        Some(t) if t != self.token => self.token = t,
                        _ => {
                            return Err(format!(
                                "{method} {url}: 401 token rejected or expired; run any glab command (e.g. `glab api user`) to refresh it, or set GITLAB_TOKEN"
                            ));
                        }
                    }
                }
                Err(ureq::Error::Status(code, _))
                    if method == "GET" && (code == 429 || code >= 500) && attempt < 5 =>
                {
                    attempt += 1;
                    eprintln!("retrying after HTTP {code}");
                    thread::sleep(Duration::from_secs(10 * attempt));
                }
                Err(ureq::Error::Status(code, r)) => {
                    return Err(format!(
                        "{method} {url}: {code} {}",
                        r.into_string().unwrap_or_default()
                    ));
                }
                Err(e) if method == "GET" && attempt < 5 => {
                    attempt += 1;
                    eprintln!("retrying after: {e}");
                    thread::sleep(Duration::from_secs(10 * attempt));
                }
                Err(e) => return Err(format!("{method} {url}: {e}")),
            }
        }
    }

    fn get(&mut self, path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
        self.call("GET", path, query, None)?
            .into_json()
            .map_err(|e| e.to_string())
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
    let open = gl.get(
        "/merge_requests",
        &[("source_branch", branch), ("state", "opened")],
    )?;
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
    });
    let mr: Value = gl
        .call("POST", "/merge_requests", &[], Some(&body))?
        .into_json()
        .map_err(|e| e.to_string())?;
    println!(
        "Created MR !{} {}",
        mr["iid"],
        mr["web_url"].as_str().unwrap_or("")
    );
    Ok(mr)
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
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
            let host = if scheme.starts_with("http") {
                host
            } else {
                host.split(':').next()?
            };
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

fn finished(status: &str) -> bool {
    matches!(
        status,
        "success" | "failed" | "canceled" | "skipped" | "manual"
    )
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.lines()
        .map(|l| l.rsplit('\r').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

fn pipelines_for(gl: &mut Gitlab, iid: &str, sha: &str) -> Result<Vec<Value>, String> {
    let mut pipelines = gl.get_all("/pipelines", &[("sha", sha)])?;
    let mr = gl.get(&format!("/merge_requests/{iid}"), &[])?;
    let head = &mr["head_pipeline"];
    if head.is_object()
        && !pipelines.iter().any(|p| p["id"] == head["id"])
        && runs_on(gl, head, sha)?
    {
        pipelines.push(head.clone());
    }
    let mut i = 0;
    while i < pipelines.len() {
        if pipelines[i]["project_id"].to_string() == gl.project {
            for bridge in gl.get_all(&format!("/pipelines/{}/bridges", pipelines[i]["id"]), &[])? {
                let child = &bridge["downstream_pipeline"];
                if child.is_object() && !pipelines.iter().any(|p| p["id"] == child["id"]) {
                    pipelines.push(child.clone());
                }
            }
        }
        i += 1;
    }
    Ok(pipelines)
}

// mr.head_pipeline lags a push, and a merged-results pipeline runs on a merge commit with HEAD as a parent.
fn runs_on(gl: &mut Gitlab, pipeline: &Value, sha: &str) -> Result<bool, String> {
    let Some(p_sha) = pipeline["sha"].as_str() else {
        return Ok(false);
    };
    if p_sha == sha {
        return Ok(true);
    }
    let commit = gl.get(&format!("/repository/commits/{p_sha}"), &[])?;
    Ok(commit["parent_ids"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == sha)))
}

fn wait_pipelines(gl: &mut Gitlab, iid: &str, sha: &str) -> Result<Vec<Value>, String> {
    let grace = 24;
    let mut polls = 0;
    let mut last = String::new();
    loop {
        let pipelines = pipelines_for(gl, iid, sha)?;
        let summary = pipelines
            .iter()
            .map(|p| format!("#{} {}", p["id"], p["status"].as_str().unwrap_or("?")))
            .collect::<Vec<_>>()
            .join(", ");
        if summary != last {
            println!(
                "Pipelines for {}: {}",
                &sha[..8],
                if summary.is_empty() {
                    "none yet"
                } else {
                    &summary
                }
            );
            last = summary;
        }
        if pipelines.is_empty() && polls >= grace {
            println!("No pipeline appeared for {sha} after {}s", grace * 5);
            return Ok(pipelines);
        }
        if !pipelines.is_empty()
            && pipelines
                .iter()
                .all(|p| finished(p["status"].as_str().unwrap_or("")))
        {
            return Ok(pipelines);
        }
        polls += 1;
        thread::sleep(Duration::from_secs(if pipelines.is_empty() {
            5
        } else {
            15
        }));
    }
}

fn report_pipeline(gl: &mut Gitlab, p: &Value) -> Result<(), String> {
    let id = p["id"].to_string();
    println!(
        "\n=== Pipeline #{id} [{}] {} {}",
        p["ref"].as_str().unwrap_or(""),
        p["status"].as_str().unwrap_or("?").to_uppercase(),
        p["web_url"].as_str().unwrap_or("")
    );
    if p["project_id"].to_string() != gl.project {
        return Ok(());
    }
    for job in gl.get_all(&format!("/pipelines/{id}/jobs"), &[("scope[]", "failed")])? {
        let allowed = if job["allow_failure"] == true {
            " (allowed to fail)"
        } else {
            ""
        };
        println!(
            "--- FAILED job {} [stage {}]{allowed} {}",
            job["name"].as_str().unwrap_or("?"),
            job["stage"].as_str().unwrap_or("?"),
            job["web_url"].as_str().unwrap_or("")
        );
        let trace = gl
            .call("GET", &format!("/jobs/{}/trace", job["id"]), &[], None)?
            .into_string()
            .unwrap_or_default();
        let trace = strip_ansi(&trace);
        let lines: Vec<&str> = trace.lines().collect();
        for line in &lines[lines.len().saturating_sub(40)..] {
            println!("    {line}");
        }
    }
    Ok(())
}

fn report_discussions(gl: &mut Gitlab, iid: &str) -> Result<usize, String> {
    let mut open = 0;
    for d in gl.get_all(&format!("/merge_requests/{iid}/discussions"), &[])? {
        let notes: Vec<&Value> = d["notes"]
            .as_array()
            .map(|n| n.iter().filter(|n| n["system"] != true).collect())
            .unwrap_or_default();
        let Some(first) = notes.first() else { continue };
        let resolvable = notes.iter().any(|n| n["resolvable"] == true);
        if resolvable
            && notes
                .iter()
                .filter(|n| n["resolvable"] == true)
                .all(|n| n["resolved"] == true)
        {
            continue;
        }
        open += 1;
        let pos = &first["position"];
        let loc = match (pos["new_path"].as_str(), pos["new_line"].as_i64()) {
            (Some(path), Some(line)) => format!(" {path}:{line}"),
            (Some(path), None) => format!(" {path}"),
            _ => String::new(),
        };
        println!(
            "\n=== {} thread{loc}",
            if resolvable { "Unresolved" } else { "Comment" }
        );
        for n in notes {
            println!(
                "--- @{} {}",
                n["author"]["username"].as_str().unwrap_or("?"),
                n["created_at"].as_str().unwrap_or("")
            );
            println!("{}", n["body"].as_str().unwrap_or(""));
        }
    }
    Ok(open)
}

fn run() -> Result<i32, String> {
    let branch =
        git(&["symbolic-ref", "--short", "HEAD"]).map_err(|_| "not on a branch (detached HEAD)")?;
    let url = git(&["remote", "get-url", REMOTE])?;
    let (host, project) = parse_remote(&url).ok_or(format!("cannot parse remote url {url}"))?;
    let token = token_for(&host)?;
    let mut gl = Gitlab {
        api: glab_host(&host)?.0,
        host,
        token,
        project,
    };
    let project = gl.get("", &[])?;
    gl.project = project["id"].to_string();
    let default = project["default_branch"]
        .as_str()
        .unwrap_or("main")
        .to_string();
    if branch == default {
        return Err(format!(
            "{branch} is the default branch; switch to a feature branch"
        ));
    }
    sync(&branch)?;
    let mr = ensure_mr(&mut gl, &branch, &default)?;
    let iid = mr["iid"].to_string();
    let sha = git(&["rev-parse", "HEAD"])?;
    let pipelines = wait_pipelines(&mut gl, &iid, &sha)?;
    for p in &pipelines {
        report_pipeline(&mut gl, p)?;
    }
    let threads = report_discussions(&mut gl, &iid)?;
    let failed = pipelines
        .iter()
        .filter(|p| matches!(p["status"].as_str(), Some("failed" | "canceled")))
        .count();
    println!(
        "\nRESULT: {} pipeline(s), {failed} failed/canceled, {threads} open MR thread(s) {}",
        pipelines.len(),
        mr["web_url"].as_str().unwrap_or("")
    );
    Ok(if failed > 0 { 1 } else { 0 })
}

const CLAUDE_MD_HEADING: &str = "## Pushing and merge requests (crusync)";

const CLAUDE_MD_TEXT: &str = "Never run `git push` to synchronize MR,
Commit your work, then run `crusync`. It rebases the branch onto its remote, pushes, creates the
MR if there is none, waits for every pipeline on the pushed commit, and prints failed jobs with
their log tails and every open MR thread, bot comments included.
- Exit 0: no failed or canceled pipelines detected. Check for missing, manual or skipped
  pipelines before claiming CI passed. Read and address every open thread it printed.
- Exit 1: a pipeline failed or was canceled. Investigate, fix as needed and run `crusync` again.
- Exit 2: it stopped (uncommitted changes, rebase conflict, missing token). Read the message;
  on a conflict, resolve it with the user rather than force-pushing.
Do not report the work as done until `crusync` exits 0 and no open thread is left unanswered.
";

fn install_claude_md(path: Option<String>) -> Result<i32, String> {
    let path = match path {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(git(&["rev-parse", "--show-toplevel"])?).join("CLAUDE.md"),
    };
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if existing.contains(CLAUDE_MD_HEADING) {
        println!("{} already has the crusync instructions", path.display());
        return Ok(0);
    }
    let sep = if existing.is_empty() {
        ""
    } else if existing.ends_with("\n\n") {
        ""
    } else if existing.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    fs::write(
        &path,
        format!("{existing}{sep}{CLAUDE_MD_HEADING}\n\n{CLAUDE_MD_TEXT}"),
    )
    .map_err(|e| format!("{}: {e}", path.display()))?;
    println!("Added crusync instructions to {}", path.display());
    Ok(0)
}

const USAGE: &str = "usage: crusync                    sync branch, ensure MR, wait for pipelines
       crusync --claude-md [PATH]   add 'never push, use crusync' to CLAUDE.md (default: repo root)";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None => run(),
        Some("--claude-md") if args.len() <= 2 => install_claude_md(args.get(1).cloned()),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(0)
        }
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(code) => exit(code),
        Err(e) => {
            eprintln!("crusync: {e}");
            exit(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_glab, parse_remote, strip_ansi};

    #[test]
    fn glab_config() {
        let cfg = "host: gitlab.com\nhosts:\n    gitlab.com:\n        api_protocol: https\n        api_host: gitlab.com\n        token: !!null abc\n        proxy:\n";
        let (api, token) = parse_glab(cfg, "gitlab.com").unwrap().unwrap();
        assert_eq!(api, "https://gitlab.com/api/v4");
        assert_eq!(token.as_deref(), Some("abc"));
        assert!(parse_glab(cfg, "other.host").unwrap().is_none());
    }

    #[test]
    fn ansi() {
        assert_eq!(
            strip_ansi("\x1b[0Ksection_start:1:x\r\x1b[0K\x1b[32;1mok\x1b[0;m\nb"),
            "ok\nb"
        );
    }

    #[test]
    fn remotes() {
        let p = |u| parse_remote(u).map(|(h, p)| format!("{h} {p}"));
        assert_eq!(
            p("git@gitlab.com:a/b/c.git").as_deref(),
            Some("gitlab.com a/b/c")
        );
        assert_eq!(
            p("ssh://git@gitlab.x.io:2222/a/b.git").as_deref(),
            Some("gitlab.x.io a/b")
        );
        assert_eq!(
            p("https://gitlab.com/a/b/c").as_deref(),
            Some("gitlab.com a/b/c")
        );
        assert_eq!(
            p("https://oauth2:tok@gl.local:8443/g/p.git/").as_deref(),
            Some("gl.local:8443 g/p")
        );
        assert_eq!(p("nonsense"), None);
    }
}
