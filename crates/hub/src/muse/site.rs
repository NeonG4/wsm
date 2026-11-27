//! Muse's website: `site/` in the workshop is a clone of the site's own repo (a static site that
//! its host, e.g. Vercel, deploys on every push). Muse edits it freely; the hub publishes it, never
//! Muse: after a session that finished, the hub checks what would go public (no secrets, nothing
//! about this computer, static files only, sane sizes), commits as Muse and pushes.
//!
//! The repo is pinned the first time the hub sees `site/` (its origin URL and branch, kept in
//! hub_kv), and the hub pushes to that URL, so changing `site/`'s remotes can't redirect a push.
//! Commits and pushes skip git hooks.
//!
//! Commits are by "Muse" with an email pinned the same way, from `site/`'s own git config
//! (`git config user.email` in `site/`): hosts like Vercel only deploy commits whose author email
//! belongs to the project's owner, so it's the owner's GitHub noreply address, never a real one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wsm_protocol::PushNotification;

use crate::coding::git;
use crate::state::Hub;

/// The site's folder in the workshop.
pub const DIR: &str = "site";
const REMOTE_KEY: &str = "muse.site.remote";
const BRANCH_KEY: &str = "muse.site.branch";
/// The last commit the hub pushed.
const PUSHED_KEY: &str = "muse.site.pushed";
/// Why the last publish was held, for the next session.
const HELD_KEY: &str = "muse.site.held";
/// The commit author's email (see the module docs).
const EMAIL_KEY: &str = "muse.site.email";
/// The email when none is pinned: commits go through, but hosts that check authors won't deploy.
const NO_EMAIL: &str = "muse@localhost";

const MAX_FILE: u64 = 20 * 1024 * 1024;
const MAX_TOTAL: u64 = 200 * 1024 * 1024;
const MAX_FILES: usize = 10_000;
/// Text files bigger than this aren't scanned (they'd be data, and still size-checked).
const MAX_SCAN: u64 = 5 * 1024 * 1024;

/// The pinned repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    pub remote: String,
    pub branch: String,
}

fn pinned(hub: &Hub) -> Option<Pinned> {
    let get = |k| hub.store.kv_get(k).ok().flatten().filter(|s: &String| !s.is_empty());
    Some(Pinned { remote: get(REMOTE_KEY)?, branch: get(BRANCH_KEY)? })
}

fn author_email(hub: &Hub) -> Option<String> {
    hub.store.kv_get(EMAIL_KEY).ok().flatten().filter(|s| !s.is_empty())
}

fn site(dir: &Path) -> Option<PathBuf> {
    let s = dir.join(DIR);
    s.join(".git").exists().then_some(s)
}

/// Before a session: pin the repo (first time), bring `site/` up to date with it, and say what
/// Muse should know. None when there's no site.
pub async fn prepare(hub: &Arc<Hub>, dir: &Path) -> Option<String> {
    let site = site(dir)?;
    let pin = match pinned(hub) {
        Some(p) => p,
        None => {
            let remote = git(&site, &["remote", "get-url", "origin"]).await.ok()?.trim().to_string();
            let branch = git(&site, &["symbolic-ref", "--short", "HEAD"]).await.ok()?.trim().to_string();
            if remote.is_empty() || branch.is_empty() {
                return None;
            }
            let _ = hub.store.kv_set(REMOTE_KEY, &remote);
            let _ = hub.store.kv_set(BRANCH_KEY, &branch);
            if let Ok(head) = git(&site, &["rev-parse", "HEAD"]).await {
                let _ = hub.store.kv_set(PUSHED_KEY, head.trim());
            }
            tracing::info!(%remote, %branch, "Muse's website pinned");
            Pinned { remote, branch }
        }
    };
    if author_email(hub).is_none()
        && let Ok(email) = git(&site, &["config", "--local", "user.email"]).await
        && !email.trim().is_empty()
    {
        let _ = hub.store.kv_set(EMAIL_KEY, email.trim());
        tracing::info!(email = email.trim(), "Muse's website commit email pinned");
    }
    let mut note = format!(
        "Your website: {DIR}/ is the repo behind it ({}). Whatever is in {DIR}/ goes live automatically after this \
session if the session finishes; a session that's cut off publishes nothing until it finishes.",
        pin.remote
    );
    // Someone may have changed the site elsewhere: catch up (fast-forward only, never losing work).
    if git(&site, &["fetch", "-q", &pin.remote, &pin.branch]).await.is_ok()
        && let Err(e) = git(&site, &["merge", "--ff-only", "-q", "FETCH_HEAD"]).await
    {
        tracing::warn!("couldn't bring Muse's website up to date: {e}");
        note.push_str(&format!(
            " (The hub couldn't bring {DIR}/ up to date with the live repo: {}. Leave git alone; tell the user through the outbox if it matters.)",
            crate::assistant::clip(&e, 160)
        ));
    }
    if let Some(why) = hub.store.kv_get(HELD_KEY).ok().flatten() {
        note.push_str(&format!(" Last time the hub held your site update back: {why}. Fix that and it goes out after this session."));
    }
    Some(note)
}

/// What a publish did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Published { hash: String, files: Vec<String> },
    /// Not pushed: something that mustn't go public, or isn't allowed.
    Held(String),
    Failed(String),
}

/// After a finished session: check `site/`, commit and push it. None when there's no site.
pub async fn publish(hub: &Arc<Hub>, dir: &Path, message: &str) -> Option<Outcome> {
    let site = site(dir)?;
    let out = publish_in(hub, &site, message).await;
    match &out {
        Outcome::Held(why) => {
            let _ = hub.store.kv_set(HELD_KEY, why);
            note_held(dir, why);
            broadcast(hub, "✦ Muse's website update was held".into(), why.clone());
        }
        Outcome::Published { files, .. } => {
            let _ = hub.store.kv_delete(HELD_KEY);
            let shown: Vec<&str> = files.iter().take(4).map(String::as_str).collect();
            let more = if files.len() > 4 { format!(" and {} more", files.len() - 4) } else { String::new() };
            let body = format!("{} file{} changed: {}{more}", files.len(), if files.len() == 1 { "" } else { "s" }, shown.join(", "));
            broadcast(hub, "✦ Muse updated its website".into(), body);
        }
        Outcome::Unchanged => {
            let _ = hub.store.kv_delete(HELD_KEY);
        }
        Outcome::Failed(why) => broadcast(hub, "✦ Muse's website didn't publish".into(), why.clone()),
    }
    Some(out)
}

async fn publish_in(hub: &Hub, site: &Path, message: &str) -> Outcome {
    let Some(pin) = pinned(hub) else { return Outcome::Held("the hub hasn't pinned the site's repo yet".into()) };
    let listed = match git(site, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"]).await {
        Ok(l) => l,
        Err(e) => return Outcome::Failed(format!("couldn't list the site's files: {e}")),
    };
    let files: Vec<&str> = listed.split('\0').filter(|f| !f.is_empty()).collect();
    if let Err(why) = check(site, &files, &forbidden().await) {
        return Outcome::Held(why);
    }
    if let Err(e) = git(site, &["add", "-A"]).await {
        return Outcome::Failed(format!("git add failed: {e}"));
    }
    let staged = git(site, &["diff", "--cached", "--name-only"]).await.unwrap_or_default();
    let changed: Vec<String> = staged.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    if !changed.is_empty() {
        let m = format!("{message}\n\nPublished by the Workstation Manager hub for Muse.");
        let email = format!("user.email={}", author_email(hub).as_deref().unwrap_or(NO_EMAIL));
        if let Err(e) = git(site, &["-c", "user.name=Muse", "-c", &email, "commit", "--no-verify", "-q", "-m", &m]).await {
            return Outcome::Failed(format!("git commit failed: {e}"));
        }
    }
    let head = git(site, &["rev-parse", "HEAD"]).await.unwrap_or_default().trim().to_string();
    let pushed = hub.store.kv_get(PUSHED_KEY).ok().flatten().unwrap_or_default();
    if head.is_empty() || (changed.is_empty() && head == pushed) {
        return Outcome::Unchanged;
    }
    let target = format!("HEAD:refs/heads/{}", pin.branch);
    if let Err(e) = git(site, &["push", "--no-verify", "-q", &pin.remote, &target]).await {
        return Outcome::Failed(format!("git push failed: {}", crate::assistant::clip(&e, 200)));
    }
    let _ = hub.store.kv_set(PUSHED_KEY, &head);
    let files = if changed.is_empty() { vec!["(earlier changes)".to_string()] } else { changed };
    Outcome::Published { hash: head.chars().take(7).collect(), files }
}

/// Text that must never go public from this computer: where it keeps its files, its tailnet,
/// the user's git email.
async fn forbidden() -> Vec<String> {
    let mut out = vec![".ts.net".to_string()];
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        let home = home.to_string_lossy().to_lowercase();
        if home.len() > 3 {
            out.push(home.replace('/', "\\"));
            out.push(home.replace('\\', "/"));
            // Git Bash's spelling: /c/users/name
            if let Some((drive, rest)) = home.replace('\\', "/").split_once(":/") {
                out.push(format!("/{drive}/{rest}"));
            }
        }
    }
    if let Ok(email) = git(Path::new("."), &["config", "--global", "user.email"]).await {
        let email = email.trim().to_lowercase();
        if email.contains('@') {
            out.push(email);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Why these files can't go public, if they can't.
fn check(site: &Path, files: &[&str], forbidden: &[String]) -> Result<(), String> {
    if files.len() > MAX_FILES {
        return Err(format!("the site has {} files; the limit is {MAX_FILES}", files.len()));
    }
    let mut total = 0;
    for f in files {
        let lower = f.to_lowercase();
        let parts: Vec<&str> = lower.split('/').collect();
        let top = parts[0];
        let name = parts.last().copied().unwrap_or("");
        if top == "api" || (name.starts_with("middleware.") && parts.len() == 1) {
            return Err(format!("{f} would run server code; the site is static files only"));
        }
        if name.starts_with(".env") || matches!(name, ".npmrc" | ".netrc" | "id_rsa" | "id_ed25519") || name.ends_with(".pem") || name.ends_with(".key") {
            return Err(format!("{f} looks like a secrets file"));
        }
        let path = site.join(f);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue }; // deleted: fine
        if meta.file_type().is_symlink() {
            return Err(format!("{f} is a link; publish real files only"));
        }
        if meta.len() > MAX_FILE {
            return Err(format!("{f} is {} MB; keep each file under {} MB", meta.len() / 1_048_576, MAX_FILE / 1_048_576));
        }
        total += meta.len();
        if meta.len() <= MAX_SCAN
            && let Ok(bytes) = std::fs::read(&path)
            && !bytes.iter().take(8000).any(|b| *b == 0)
        {
            let text = String::from_utf8_lossy(&bytes);
            if let Some(what) = secret_in(&text, forbidden) {
                return Err(format!("{f} contains {what}"));
            }
        }
    }
    if total > MAX_TOTAL {
        return Err(format!("the site is {} MB; keep it under {} MB", total / 1_048_576, MAX_TOTAL / 1_048_576));
    }
    Ok(())
}

/// Something in `text` that mustn't be published, described (never quoted).
fn secret_in(text: &str, forbidden: &[String]) -> Option<String> {
    if text.contains("PRIVATE KEY-----") {
        return Some("a private key".into());
    }
    // (prefix, shortest believable rest, what it is)
    const TOKENS: &[(&str, usize, &str)] = &[
        ("ghp_", 30, "a GitHub token"),
        ("gho_", 30, "a GitHub token"),
        ("ghs_", 30, "a GitHub token"),
        ("github_pat_", 30, "a GitHub token"),
        ("sk-ant-", 20, "an Anthropic API key"),
        ("sk-proj-", 20, "an OpenAI API key"),
        ("sk-", 40, "an API key"),
        ("xoxb-", 10, "a Slack token"),
        ("xoxp-", 10, "a Slack token"),
        ("AKIA", 16, "an AWS key"),
        ("wsmk_", 16, "a Workstation Manager key"),
        ("AIza", 30, "a Google API key"),
    ];
    for (prefix, min, what) in TOKENS {
        let mut from = 0;
        while let Some(i) = text[from..].find(prefix) {
            let at = from + i;
            let before_ok = text[..at].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric());
            let rest = text[at + prefix.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').count();
            if before_ok && rest >= *min {
                return Some((*what).into());
            }
            from = at + prefix.len();
        }
    }
    let lower = text.to_lowercase();
    if let Some(f) = forbidden.iter().find(|f| lower.contains(f.as_str())) {
        return Some(if f.contains('@') {
            "the user's email address".into()
        } else if f.contains("ts.net") {
            "a tailnet address".into()
        } else {
            format!("a path on this computer ({f})")
        });
    }
    None
}

/// Tell Muse, in its inbox, why its update didn't go out.
fn note_held(dir: &Path, why: &str) {
    let inbox = dir.join("inbox");
    let stamp = jiff::Zoned::now().strftime("%Y-%m-%d-%H%M%S").to_string();
    let body = format!(
        "# Your website update was held\n\nFrom the hub, {}. Nothing was pushed, because {why}.\n\nFix it in {DIR}/ and it \
goes out after your next session that finishes. (Move this note to done/ once handled.)\n",
        jiff::Zoned::now().strftime("%A %-d %B %Y, %H:%M")
    );
    let _ = std::fs::create_dir_all(&inbox);
    let _ = std::fs::write(inbox.join(format!("site-held-{stamp}.md")), body);
}

fn broadcast(hub: &Arc<Hub>, title: String, body: String) {
    hub.alert(crate::alerts::AlertEvent::Broadcast(PushNotification {
        title,
        body: crate::agents::first_sentence(&body),
        tag: Some("muse:site".into()),
        url: Some("#/".into()),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_this_computer_stay_private() {
        let forbidden = vec![".ts.net".to_string(), "c:\\users\\me".to_string(), "me@example.com".to_string()];
        let s = |t: &str| secret_in(t, &forbidden);
        assert_eq!(s("const key = 'ghp_0123456789abcdefghijABCDEFGHIJ0123';").as_deref(), Some("a GitHub token"));
        assert_eq!(s("sk-ant-api03-abcdefghijklmnopqrstuvwxyz").as_deref(), Some("an Anthropic API key"));
        assert_eq!(s("-----BEGIN OPENSSH PRIVATE KEY-----").as_deref(), Some("a private key"));
        assert_eq!(s("see https://box.tail1234.ts.net/api").as_deref(), Some("a tailnet address"));
        assert_eq!(s("saved in C:\\Users\\Me\\muse").as_deref(), Some("a path on this computer (c:\\users\\me)"));
        assert_eq!(s("write to ME@example.com").as_deref(), Some("the user's email address"));
        // Ordinary words that merely start the same way.
        assert_eq!(s("task-runner, desk-lamp, sk-8 park, risk-free, AKIAbc"), None);
        assert_eq!(s("<p>A sundial for any wall.</p>"), None);
    }

    #[tokio::test]
    async fn the_hub_publishes_to_the_pinned_repo_and_holds_back_secrets() {
        let root = std::env::temp_dir().join(format!("wsm-site-{}", crate::store::Store::new_id()));
        let (live, other, work) = (root.join("live.git"), root.join("other.git"), root.join("muse"));
        std::fs::create_dir_all(&work).unwrap();
        for bare in [&live, &other] {
            git(&root, &["init", "-q", "--bare", "-b", "main", &bare.to_string_lossy()]).await.unwrap();
        }
        git(&work, &["clone", "-q", &live.to_string_lossy(), DIR]).await.unwrap();
        let site = work.join(DIR);
        git(&site, &["symbolic-ref", "HEAD", "refs/heads/main"]).await.unwrap();
        let hub = Arc::new(Hub::new(crate::HubConfig::default(), crate::Store::open_in_memory().unwrap()));
        let log = |repo: PathBuf| async move { git(&repo, &["log", "-1", "--format=%an|%s", "main"]).await };
        let owner = "1+owner@users.noreply.github.com";
        git(&site, &["config", "user.email", owner]).await.unwrap();

        let note = prepare(&hub, &work).await.unwrap();
        assert!(note.contains("goes live automatically after this session"), "{note}");
        assert_eq!(pinned(&hub).unwrap(), Pinned { remote: live.to_string_lossy().into(), branch: "main".into() });

        std::fs::write(site.join("index.html"), "<h1>Muse</h1>").unwrap();
        let out = publish(&hub, &work, "Muse session #26").await.unwrap();
        assert!(matches!(&out, Outcome::Published { files, .. } if files == &["index.html".to_string()]), "{out:?}");
        assert_eq!(log(live.clone()).await.unwrap().trim(), "Muse|Muse session #26");
        let emails = git(&live, &["log", "-1", "--format=%ae %ce", "main"]).await.unwrap();
        assert_eq!(emails.trim(), format!("{owner} {owner}"), "authored with the pinned email, so the host deploys it");
        assert_eq!(publish(&hub, &work, "again").await.unwrap(), Outcome::Unchanged);

        // Pointing site/ somewhere else doesn't move where the hub pushes, or who it commits as.
        git(&site, &["remote", "set-url", "origin", &other.to_string_lossy()]).await.unwrap();
        git(&site, &["config", "user.email", "someone@example.com"]).await.unwrap();
        assert!(prepare(&hub, &work).await.is_some());
        std::fs::write(site.join("about.html"), "<p>About</p>").unwrap();
        assert!(matches!(publish(&hub, &work, "Muse session #27").await.unwrap(), Outcome::Published { .. }));
        assert_eq!(log(live.clone()).await.unwrap().trim(), "Muse|Muse session #27");
        assert!(log(other.clone()).await.is_err(), "nothing went to the other repo");
        assert_eq!(git(&live, &["log", "-1", "--format=%ae", "main"]).await.unwrap().trim(), owner);

        // A secret: nothing is pushed, Muse finds out in its inbox, and the next session is told.
        std::fs::write(site.join("app.js"), "const t = 'ghp_0123456789abcdefghijABCDEFGHIJ0123';").unwrap();
        assert_eq!(publish(&hub, &work, "Muse session #28").await.unwrap(), Outcome::Held("app.js contains a GitHub token".into()));
        assert_eq!(log(live.clone()).await.unwrap().trim(), "Muse|Muse session #27");
        assert!(std::fs::read_dir(work.join("inbox")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("site-held-")));
        assert!(prepare(&hub, &work).await.unwrap().contains("held your site update back: app.js contains a GitHub token"));
        std::fs::remove_file(site.join("app.js")).unwrap();
        assert_eq!(publish(&hub, &work, "Muse session #29").await.unwrap(), Outcome::Unchanged);
        assert!(!prepare(&hub, &work).await.unwrap().contains("held"), "cleared once fixed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_static_files_of_a_sane_size() {
        let dir = std::env::temp_dir().join(format!("wsm-site-{}", crate::store::Store::new_id()));
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        std::fs::write(dir.join("index.html"), "<h1>Hi</h1>").unwrap();
        std::fs::write(dir.join("tools/a.js"), "let x = 1;").unwrap();
        assert_eq!(check(&dir, &["index.html", "tools/a.js", "gone.html"], &[]), Ok(()));
        assert!(check(&dir, &["api/hello.js"], &[]).unwrap_err().contains("server code"));
        assert!(check(&dir, &["middleware.ts"], &[]).unwrap_err().contains("server code"));
        assert_eq!(check(&dir, &["tools/middleware.js"], &[]), Ok(()), "only the top-level one runs");
        assert!(check(&dir, &[".env.local"], &[]).unwrap_err().contains("secrets file"));
        std::fs::write(dir.join("tools/b.js"), "fetch('https://x.tail1.ts.net')").unwrap();
        assert_eq!(check(&dir, &["tools/b.js"], &[".ts.net".into()]).unwrap_err(), "tools/b.js contains a tailnet address");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
