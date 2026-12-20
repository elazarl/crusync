use std::process::{Command, exit};

const REMOTE: &str = "origin";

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
    let (_host, _project) = parse_remote(&url).ok_or(format!("cannot parse remote url {url}"))?;
    sync(&branch)?;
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
