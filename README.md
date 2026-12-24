# crusync

Run `crusync` on a GitLab feature branch to push your commits, open a merge request if needed, and follow CI. It prints the last 40 lines of failed jobs and lists open review threads, including bot comments.

## Install on macOS

For Apple Silicon and Intel Macs with Git installed, run this in Terminal.

```sh
curl -fsSL https://raw.githubusercontent.com/elazarl/crusync/v0.1.1/install.sh | sh
```

The [installer](install.sh) checks the universal binary's SHA-256 digest and installs it in `~/.local/bin` without sudo. If that directory is missing from your PATH, add this line to `~/.zshrc` and run it in your current shell.

```sh
export PATH="$HOME/.local/bin:$PATH"
```

## Use with GitLab

Authenticate with the GitLab host used by your repository's `origin`. For GitLab.com with Homebrew, run

```sh
brew install glab
glab auth login --hostname gitlab.com
```

You can also set `GITLAB_TOKEN` to a personal access token with the `api` scope. Git needs push access to `origin` separately.

Commit your changes on a feature branch, then run

```sh
crusync
```

If the same branch exists on `origin`, crusync rebases onto it before pushing. A conflict aborts the rebase. A new merge request targets the default branch and uses the latest commit's subject and body.

Exit code 1 means a pipeline failed or was canceled. Exit code 2 means the command stopped with an error. Exit code 0 means no failures were detected. Check the output for missing, skipped or manual pipelines and open discussions.

## Using Claude Code

In each GitLab repository where you want Claude to use crusync, run

```sh
crusync --claude-md
```

This adds a section to the repository's root `CLAUDE.md` asking Claude to commit, run crusync instead of pushing directly, and address CI failures and review comments. Running it again skips the existing section. Review the change before committing it for your team.
