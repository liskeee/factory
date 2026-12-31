use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use workflow::{
    Checks, HostedRepository, Hosting, HostingError, Published, PublishedPullRequest, PullRequest,
    PullState, RedCheck, Review, ReviewComment,
};

const API: &str = "https://api.github.com";
const LOG_LINES: usize = 80;
const LOG_BYTES: usize = 20_000;
const CHECK_PAGES: u32 = 10;

type Credential = Box<dyn Fn() -> Result<String, String> + Send>;

pub struct GitHub {
    credential: Credential,
    requests: Cell<u64>,
    rate_limit: RefCell<Option<RateLimit>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimit {
    pub remaining: u64,
    pub limit: u64,
    pub reset: u64,
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Result<Value, HostingError> {
        serde_json::from_slice(&self.body).map_err(|error| {
            HostingError::Transient(format!("the hosting answered no JSON: {error}"))
        })
    }
}

impl GitHub {
    pub fn new(credential: Credential) -> GitHub {
        GitHub {
            credential,
            requests: Cell::new(0),
            rate_limit: RefCell::new(None),
        }
    }

    pub fn requests(&self) -> u64 {
        self.requests.get()
    }

    pub fn rate_limit(&self) -> Option<RateLimit> {
        self.rate_limit.borrow().clone()
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Answer, HostingError> {
        let token = (self.credential)().map_err(HostingError::Login)?;
        let mut config = format!(
            "url = \"{}\"\nrequest = \"{method}\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"Accept: application/vnd.github+json\"\nheader = \"X-GitHub-Api-Version: 2022-11-28\"\nheader = \"User-Agent: factory\"\n",
            quoted(&format!("{API}{path}"))?
        );
        if let Some(body) = body {
            config.push_str(&format!(
                "header = \"Content-Type: application/json\"\ndata-raw = \"{}\"\n",
                quoted_json(&body)?
            ));
        }
        self.requests.set(self.requests.get() + 1);
        let answer = curl(&config)?;
        let number = |name: &str| answer.header(name).and_then(|value| value.parse().ok());
        if let (Some(remaining), Some(limit), Some(reset)) = (
            number("x-ratelimit-remaining"),
            number("x-ratelimit-limit"),
            number("x-ratelimit-reset"),
        ) {
            *self.rate_limit.borrow_mut() = Some(RateLimit {
                remaining,
                limit,
                reset,
            });
        }
        judged(method, path, answer, now())
    }

    // Every branch of the repository below its `branch`, as `factory/main/w1` is below `factory/main`, and each pull
    // request that was opened from one at the time `since`, written as `2026-12-01T10:15:00Z`, or later.
    pub fn published(
        &self,
        repository: &HostedRepository,
        since: &str,
    ) -> Result<Published, HostingError> {
        let Checked { slug, branch, .. } = checked(repository)?;
        let below = format!("{}/", repository.branch);
        let list = format!("/repos/{slug}/git/matching-refs/heads/{branch}?");
        let branches = self.listed(&list, |_| true)?;
        // the newest first, so the list ends at the first one that is older
        let list = format!("/repos/{slug}/pulls?state=all&sort=created&direction=desc&");
        let pulls = self.listed(&list, |last| opened(last) >= since)?;
        Ok(Published {
            branches: branches_of(&branches, &below),
            pull_requests: pulls_of(&pulls, &below, since),
        })
    }

    // the entries of a list, page by page while the hosting names a next one and the last entry is `wanted`
    fn listed(
        &self,
        path: &str,
        wanted: impl Fn(&Value) -> bool,
    ) -> Result<Vec<Value>, HostingError> {
        let mut entries = Vec::new();
        for page in 1.. {
            let path = format!("{path}per_page=100&page={page}");
            let answer = self.call("GET", &path, None)?;
            let Value::Array(listed) = answer.json()? else {
                let told = "the hosting answered no list".into();
                return Err(HostingError::Transient(told));
            };
            entries.extend(listed);
            let next = answer
                .header("link")
                .is_some_and(|link| link.contains("rel=\"next\""));
            if !next || !entries.last().is_some_and(&wanted) {
                break;
            }
        }
        Ok(entries)
    }

    fn log_of(&self, slug: &str, job: u64, last: bool) -> Result<String, HostingError> {
        let path = format!("/repos/{slug}/actions/jobs/{job}/logs");
        log_from(&path, last, self.call("GET", &path, None), |location| {
            curl(&format!("url = \"{location}\"\n"))
        })
    }
}

impl Hosting for GitHub {
    fn find_pull_request(
        &self,
        repository: &HostedRepository,
    ) -> Result<Option<PullRequest>, HostingError> {
        let Checked { slug, owner, .. } = checked(repository)?;
        let head = encoded(&format!("{owner}:{}", repository.branch));
        let answer = self.call(
            "GET",
            &format!("/repos/{slug}/pulls?head={head}&state=all&per_page=10"),
            None,
        )?;
        let found = answer.json()?;
        let number = found
            .as_array()
            .and_then(|pulls| pulls.first())
            .and_then(|pull| pull["number"].as_u64());
        match number {
            Some(number) => self.pull_request(repository, number).map(Some),
            None => Ok(None),
        }
    }

    fn pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<PullRequest, HostingError> {
        let answer = self.call(
            "GET",
            &format!("/repos/{}/pulls/{number}", checked(repository)?.slug),
            None,
        )?;
        pull_of(&answer.json()?)
    }

    fn open_pull_request(
        &self,
        repository: &HostedRepository,
        title: &str,
        body: &str,
    ) -> Result<PullRequest, HostingError> {
        let request = json!({
            "title": title,
            "body": body,
            "head": repository.branch,
            "base": repository.base,
        });
        let answer = self.call(
            "POST",
            &format!("/repos/{}/pulls", checked(repository)?.slug),
            Some(request),
        )?;
        pull_of(&answer.json()?)
    }

    fn reopen_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<PullRequest, HostingError> {
        let answer = self.call(
            "PATCH",
            &format!("/repos/{}/pulls/{number}", checked(repository)?.slug),
            Some(json!({"state": "open"})),
        )?;
        pull_of(&answer.json()?)
    }

    fn describe_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        body: &str,
    ) -> Result<(), HostingError> {
        self.call(
            "PATCH",
            &format!("/repos/{}/pulls/{number}", checked(repository)?.slug),
            Some(json!({"body": body})),
        )
        .map(|_| ())
    }

    fn merge_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        commit: &str,
    ) -> Result<(), HostingError> {
        let request = json!({"sha": commit_id(commit)?, "merge_method": "merge"});
        self.call(
            "PUT",
            &format!("/repos/{}/pulls/{number}/merge", checked(repository)?.slug),
            Some(request),
        )
        .map(|_| ())
    }

    fn on_base(&self, repository: &HostedRepository, commit: &str) -> Result<bool, HostingError> {
        let named = HostedRepository {
            branch: repository.base.clone(),
            ..repository.clone()
        };
        let Checked { slug, branch, .. } = checked(&named)?;
        let commit = commit_id(commit)?;
        let path = format!("/repos/{slug}/compare/{branch}...{commit}?per_page=1");
        held(self.call("GET", &path, None))
    }

    fn tip(
        &self,
        repository: &HostedRepository,
        branch: &str,
    ) -> Result<Option<String>, HostingError> {
        let named = HostedRepository {
            branch: branch.into(),
            ..repository.clone()
        };
        let Checked { slug, branch, .. } = checked(&named)?;
        let path = format!("/repos/{slug}/git/ref/heads/{branch}");
        tip_of(self.call("GET", &path, None))
    }

    fn checks(&self, repository: &HostedRepository, commit: &str) -> Result<Checks, HostingError> {
        let slug = checked(repository)?.slug;
        let commit = commit_id(commit)?;
        let mut runs = Vec::new();
        let mut total = None;
        for page in 1..=CHECK_PAGES {
            let answer = self.call(
                "GET",
                &format!("/repos/{slug}/commits/{commit}/check-runs?per_page=100&page={page}"),
                None,
            )?;
            let found = answer.json()?;
            let listed = found["check_runs"].as_array().cloned().unwrap_or_default();
            total = found["total_count"].as_u64();
            let empty = listed.is_empty();
            runs.extend(listed);
            if empty || total.is_none_or(|total| runs.len() as u64 >= total) {
                break;
            }
        }
        if matches!(seen(&runs, total, &[]), Seen::Pending) {
            return Ok(Checks::Pending);
        }
        // shortcut: one page of 100 commit statuses, one for each context; more when a commit carries more
        let answer = self.call(
            "GET",
            &format!("/repos/{slug}/commits/{commit}/status?per_page=100"),
            None,
        )?;
        let statuses = answer.json()?["statuses"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let red = match seen(&runs, total, &statuses) {
            Seen::Pending => return Ok(Checks::Pending),
            Seen::Unlisted => return Ok(Checks::Unlisted),
            Seen::Green => return Ok(Checks::Green),
            Seen::NoResult(checks) => return Ok(Checks::NoResult { checks }),
            Seen::Red(red) => red,
        };
        let checks = red.into_iter().map(red_check).collect();
        Ok(Checks::Red { checks })
    }

    fn red_log(
        &self,
        repository: &HostedRepository,
        checks: &[RedCheck],
        last: bool,
    ) -> Result<String, HostingError> {
        let slug = checked(repository)?.slug;
        let mut log = String::new();
        for check in checks {
            log.push_str(&check.section);
            if let Some(job) = check.job {
                let told = self.log_of(&slug, job, last)?;
                log.push_str(&format!("```\n{told}\n```\n\n"));
            }
        }
        Ok(log)
    }

    fn reviews(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<Vec<Review>, HostingError> {
        let slug = checked(repository)?.slug;
        let list = format!("/repos/{slug}/pulls/{number}/reviews?");
        Ok(reviews_of(&self.listed(&list, |_| true)?))
    }

    fn review_comments(
        &self,
        repository: &HostedRepository,
        number: u64,
    ) -> Result<Vec<ReviewComment>, HostingError> {
        let slug = checked(repository)?.slug;
        // the list of one review alone does not promise the line of a comment
        let list = format!("/repos/{slug}/pulls/{number}/comments?");
        Ok(comments_of(&self.listed(&list, |_| true)?))
    }

    fn close_pull_request(
        &self,
        repository: &HostedRepository,
        number: u64,
        comment: &str,
    ) -> Result<(), HostingError> {
        let slug = checked(repository)?.slug;
        self.call(
            "POST",
            &format!("/repos/{slug}/issues/{number}/comments"),
            Some(json!({"body": comment})),
        )?;
        self.call(
            "PATCH",
            &format!("/repos/{slug}/pulls/{number}"),
            Some(json!({"state": "closed"})),
        )
        .map(|_| ())
    }

    fn delete_branch(&self, repository: &HostedRepository) -> Result<(), HostingError> {
        let Checked { slug, branch, .. } = checked(repository)?;
        let path = format!("/repos/{slug}/git/refs/heads/{branch}");
        deleted(self.call("DELETE", &path, None))
    }
}

fn opened(pull: &Value) -> &str {
    pull["created_at"].as_str().unwrap_or_default()
}

// The hosting lists every name that begins as the one asked for, that of another instance too.
fn branches_of(references: &[Value], below: &str) -> Vec<(String, String)> {
    let branch = |reference: &Value| {
        let name = reference["ref"].as_str()?.strip_prefix("refs/heads/")?;
        let commit = reference["object"]["sha"].as_str()?;
        let below = name.starts_with(below);
        below.then(|| (name.into(), commit.into()))
    };
    references.iter().filter_map(branch).collect()
}

fn pulls_of(pulls: &[Value], below: &str, since: &str) -> Vec<PublishedPullRequest> {
    let pull = |pull: &Value| {
        let branch = pull["head"]["ref"].as_str()?;
        // anyone may open one from a branch of this name in a copy of the repository
        let own = pull["head"]["repo"]["full_name"] == pull["base"]["repo"]["full_name"];
        let wanted = own && branch.starts_with(below) && opened(pull) >= since;
        wanted.then(|| PublishedPullRequest {
            branch: branch.into(),
            number: pull["number"].as_u64().unwrap_or_default(),
            url: pull["html_url"].as_str().unwrap_or_default().into(),
            opened: opened(pull).into(),
        })
    };
    pulls.iter().filter_map(pull).collect()
}

// The commit of a branch, `None` where the hosting answers that it has none of this name.
fn tip_of(branch: Result<Answer, HostingError>) -> Result<Option<String>, HostingError> {
    match branch {
        Err(HostingError::Refused(refusal)) if refusal.contains(" answered 404: ") => Ok(None),
        branch => match branch?.json()?["object"]["sha"].as_str() {
            Some(commit) => Ok(Some(commit.to_string())),
            None => Err(HostingError::Transient(
                "the hosting answered a branch with no commit".into(),
            )),
        },
    }
}

// Whether the first side of a comparison holds the second. The hosting answers 404 for a commit that was never pushed.
fn held(comparison: Result<Answer, HostingError>) -> Result<bool, HostingError> {
    match comparison {
        Err(HostingError::Refused(refusal)) if refusal.contains(" answered 404: ") => Ok(false),
        comparison => match comparison?.json()?["ahead_by"].as_u64() {
            Some(ahead) => Ok(ahead == 0),
            None => Err(HostingError::Transient(
                "the hosting answered a comparison with no number of commits".into(),
            )),
        },
    }
}

// A branch that is gone already is deleted. The hosting answers 422 for a branch it protects too.
fn deleted(answer: Result<Answer, HostingError>) -> Result<(), HostingError> {
    match answer {
        Err(HostingError::Refused(refusal))
            if refusal.ends_with("answered 422: Reference does not exist") =>
        {
            Ok(())
        }
        other => other.map(|_| ()),
    }
}

// The log of a red job for the report. A refusal leaves a sentence in its place, since the check is red all the same,
// and so does a failure for a while at the `last` read.
fn log_from(
    path: &str,
    last: bool,
    located: Result<Answer, HostingError>,
    download: impl FnOnce(&str) -> Result<Answer, HostingError>,
) -> Result<String, HostingError> {
    let left_out = |error: &HostingError| match error {
        HostingError::Refused(_) | HostingError::Lost(_) | HostingError::Login(_) => true,
        HostingError::Transient(_) => last,
        HostingError::Spent { .. } => false,
    };
    let location = match located {
        Err(error) if left_out(&error) => None,
        answer => answer?.header("location").map(str::to_string),
    };
    let Some(location) = location else {
        return Ok("(the log of this job could not be read)".into());
    };
    let Ok(location) = quoted(&location) else {
        return Ok("(the log of this job has an address that was refused)".into());
    };
    // a message names the path, since the address itself is signed
    match download(&location) {
        Ok(answer) if answer.status == 200 => Ok(tail(&String::from_utf8_lossy(&answer.body))),
        // another host keeps the logs and is asked without the login, so a limit there spends no request budget
        Ok(answer) if !last && matches!(answer.status, 429 | 500..=599) => {
            Err(transient("GET", path, &answer))
        }
        Err(error) if !left_out(&error) => Err(error),
        _ => Ok("(the log of this job could not be downloaded)".into()),
    }
}

// The section of a red commit status in the report, which has no log.
fn status_section(context: &str, status: &Value) -> String {
    format!(
        "## {context} (failure)\n\n{}\n{}\n\n",
        status["target_url"].as_str().unwrap_or_default(),
        status["description"].as_str().unwrap_or_default(),
    )
}

fn red_check(check: &Value) -> RedCheck {
    if let Some(context) = check["context"].as_str() {
        return RedCheck {
            section: status_section(context, check),
            job: None,
        };
    }
    RedCheck {
        section: format!(
            "## {} ({})\n\n{}\n{}\n\n",
            check["name"].as_str().unwrap_or("check"),
            check["conclusion"].as_str().unwrap_or_default(),
            check["html_url"].as_str().unwrap_or_default(),
            check["output"]["title"].as_str().unwrap_or_default(),
        ),
        job: check["id"].as_u64(),
    }
}

// The reviews that decide on a pull request. One that only comments, or that is not submitted yet, changes nothing of
// what its reviewer decided before, and one that was dismissed asks for nothing more.
fn reviews_of(reviews: &[Value]) -> Vec<Review> {
    let review = |review: &Value| {
        let requests_changes = match review["state"].as_str()? {
            "CHANGES_REQUESTED" => true,
            "APPROVED" | "DISMISSED" => false,
            _ => return None,
        };
        let relation = review["author_association"].as_str();
        Some(Review {
            id: review["id"].as_u64()?,
            // the hosting has `null` for an account that is gone and shows it by this name
            reviewer: one_line(review["user"]["login"].as_str().unwrap_or("ghost")),
            requests_changes,
            trusted: matches!(relation, Some("OWNER" | "MEMBER" | "COLLABORATOR")),
            text: remark_of(review),
        })
    };
    reviews.iter().filter_map(review).collect()
}

fn comments_of(comments: &[Value]) -> Vec<ReviewComment> {
    let comment = |comment: &Value| {
        // a line that changed since has the number that it had in the review alone
        let line = comment["line"]
            .as_u64()
            .or(comment["original_line"].as_u64());
        Some(ReviewComment {
            review: comment["pull_request_review_id"].as_u64()?,
            path: one_line(comment["path"].as_str()?),
            line: line.filter(|_| comment["subject_type"] != "file"),
            text: remark_of(comment),
        })
    };
    comments.iter().filter_map(comment).collect()
}

fn remark_of(said: &Value) -> String {
    let text = said["body"].as_str().unwrap_or_default();
    text.replace("\r\n", "\n").trim_end().into()
}

// A name in a report, which no character of it leads out of its line.
fn one_line(name: &str) -> String {
    let shown = |letter: char| match letter.is_control() {
        true => letter.escape_unicode().to_string(),
        false => letter.into(),
    };
    name.chars().map(shown).collect()
}

#[derive(Debug, PartialEq)]
enum Seen<'a> {
    Pending,
    Unlisted,
    Green,
    // the name and outcome of each check with no result
    NoResult(String),
    // the red check runs and commit statuses
    Red(Vec<&'a Value>),
}

fn seen<'a>(runs: &'a [Value], total: Option<u64>, statuses: &'a [Value]) -> Seen<'a> {
    let all_listed = total.unwrap_or_default() == runs.len() as u64;
    if !all_listed
        || runs.iter().any(|run| run["status"] != "completed")
        || statuses.iter().any(|status| status["state"] == "pending")
    {
        return Seen::Pending;
    }
    if runs.is_empty() && statuses.is_empty() {
        return Seen::Unlisted;
    }
    let mut red = Vec::new();
    let mut without = Vec::new();
    let outcomes = runs
        .iter()
        .map(|run| (run, "name", run["conclusion"].as_str().unwrap_or("none")))
        .chain(statuses.iter().map(|status| {
            let state = status["state"].as_str().unwrap_or("none");
            (status, "context", state)
        }));
    for (check, name, outcome) in outcomes {
        match outcome {
            "success" | "neutral" | "skipped" => {}
            "failure" | "timed_out" => red.push(check),
            _ => without.push(format!(
                "{} {outcome}",
                check[name].as_str().unwrap_or("check")
            )),
        }
    }
    // red wins over no result
    match (red.is_empty(), without.is_empty()) {
        (false, _) => Seen::Red(red),
        (true, false) => Seen::NoResult(without.join(", ")),
        (true, true) => Seen::Green,
    }
}

fn pull_of(pull: &Value) -> Result<PullRequest, HostingError> {
    let state = match (pull["state"].as_str(), pull["merged"].as_bool()) {
        (_, Some(true)) => PullState::Merged,
        (Some("open"), _) => PullState::Open,
        (Some("closed"), _) => PullState::Closed,
        _ => {
            return Err(HostingError::Transient(
                "the hosting answered a pull request with no state".into(),
            ));
        }
    };
    Ok(PullRequest {
        number: pull["number"].as_u64().unwrap_or_default(),
        url: pull["html_url"].as_str().unwrap_or_default().to_string(),
        state,
        head: pull["head"]["sha"].as_str().unwrap_or_default().to_string(),
        conflicts: pull["mergeable"].as_bool().map(|mergeable| !mergeable),
        // the hosting has `null` for none
        body: pull["body"].as_str().unwrap_or_default().to_string(),
        updated: pull["updated_at"].as_str().unwrap_or_default().to_string(),
    })
}

fn curl(config: &str) -> Result<Answer, HostingError> {
    let mut child = Command::new("curl")
        .args([
            // no `.curlrc` of the owner changes a request or hides its answer; curl takes this as its first argument alone
            "--disable",
            "--silent",
            "--show-error",
            "--include",
            "--max-time",
            "60",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| HostingError::Transient(format!("cannot start curl: {error}")))?;
    if let Some(mut input) = child.stdin.take() {
        input
            .write_all(config.as_bytes())
            .map_err(|error| HostingError::Transient(format!("cannot instruct curl: {error}")))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| HostingError::Transient(format!("curl failed: {error}")))?;
    if !output.status.success() {
        return Err(HostingError::Transient(format!(
            "the hosting was not reached: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    parse(&output.stdout)
        .ok_or_else(|| HostingError::Transient("the hosting answered no HTTP response".into()))
}

fn parse(raw: &[u8]) -> Option<Answer> {
    let mut rest = raw;
    loop {
        let end = rest.windows(4).position(|window| window == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 4..];
        let mut lines = head.split("\r\n");
        let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
        let more = rest.starts_with(b"HTTP/");
        if more && (status < 200 || head.contains("Connection established")) {
            continue;
        }
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
            .collect();
        return Some(Answer {
            status,
            headers,
            body: rest.to_vec(),
        });
    }
}

fn quoted(text: &str) -> Result<String, HostingError> {
    if text.chars().any(char::is_control) {
        return Err(HostingError::Refused(
            "refused a value with a control character for the hosting request".into(),
        ));
    }
    Ok(text.replace('\\', "\\\\").replace('"', "\\\""))
}

// The JSON of a request body as a config value. `quoted` takes no control character, and serde_json escapes only those
// below U+0020.
fn quoted_json(body: &Value) -> Result<String, HostingError> {
    let escaped: String = body
        .to_string()
        .chars()
        .map(|letter| match letter.is_control() {
            true => format!("\\u{:04x}", u32::from(letter)),
            false => letter.into(),
        })
        .collect();
    quoted(&escaped)
}

struct Checked {
    slug: String,
    owner: String,
    branch: String,
}

fn checked(repository: &HostedRepository) -> Result<Checked, HostingError> {
    let refused = |what: &str| {
        HostingError::Refused(format!(
            "refused the {what} of the repository {}",
            repository.name
        ))
    };
    let part = |text: &str| {
        !text.is_empty()
            && text != "."
            && text != ".."
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    };
    let (owner, name) = repository
        .slug
        .split_once('/')
        .filter(|(owner, name)| part(owner) && part(name))
        .ok_or_else(|| refused("address"))?;
    let branch = &repository.branch;
    if !workflow::branch_name(branch) {
        return Err(refused("branch"));
    }
    Ok(Checked {
        slug: format!("{}/{}", encoded(owner), encoded(name)),
        owner: encoded(owner),
        branch: branch.split('/').map(encoded).collect::<Vec<_>>().join("/"),
    })
}

fn encoded(text: &str) -> String {
    text.bytes()
        .map(
            |byte| match byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                true => (byte as char).to_string(),
                false => format!("%{byte:02X}"),
            },
        )
        .collect()
}

fn commit_id(commit: &str) -> Result<&str, HostingError> {
    let hex = commit
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    match hex && (commit.len() == 40 || commit.len() == 64) {
        true => Ok(commit),
        false => Err(HostingError::Refused(format!(
            "refused the commit id {}",
            commit.escape_default()
        ))),
    }
}

// in seconds since the Unix epoch
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

// The answer of the hosting at `now`, in seconds since the Unix epoch: a spent budget waits until the
// time a secondary limit gives in `retry-after`, or else the reset of a primary limit with no request left.
// A limit with no such time, or with a reset that the clock of this machine has passed, waits the minute that
// GitHub asks for at the least.
// shortcut: one minute at each such answer, and then every waiting work asks at once, where GitHub asks for waits that
// grow while a secondary limit goes on; double the minute at each one in a row once a limit outlasts a few of them
// A redirect is the answer of a repository renamed or moved, so a refusal. Only the log of a job,
// `/repos/<owner>/<name>/actions/jobs/<job>/logs`, is answered with the address to download it from.
fn judged(method: &str, path: &str, answer: Answer, now: u64) -> Result<Answer, HostingError> {
    // no time that is meant is past 32 bits, and a larger one would overflow the wait
    let number = |name: &str| {
        answer
            .header(name)
            .and_then(|value| value.parse::<u32>().ok())
            .map(u64::from)
    };
    let spent = match (number("retry-after"), number("x-ratelimit-remaining")) {
        (Some(after), _) => Some(now + after),
        (None, Some(0)) => number("x-ratelimit-reset").filter(|resets_at| *resets_at >= now),
        _ => None,
    };
    match (answer.status, spent) {
        (200..=299, _) => Ok(answer),
        (300..=399, _) if path.split('/').nth(4) == Some("actions") && path.ends_with("/logs") => {
            Ok(answer)
        }
        (403 | 429, spent)
            if spent.is_some() || message(&answer).to_lowercase().contains("rate limit") =>
        {
            // the turns that wait say only that the budget is spent, so this names the request and the limit it met;
            // `eprintln` would panic where the line cannot be written, and end the turn
            let _ = writeln!(
                io::stderr(),
                "factory-engine: {method} {path} answered {}: {}",
                answer.status,
                message(&answer).escape_debug()
            );
            Err(HostingError::Spent {
                resets_at: spent.unwrap_or(now + 60),
            })
        }
        (429 | 500..=599, _) => Err(transient(method, path, &answer)),
        // another merge moved the base branch at the same moment
        (405, _) if message(&answer).starts_with("Base branch was modified") => {
            Err(transient(method, path, &answer))
        }
        (401, _) => Err(HostingError::Login(format!(
            "{method} {path} answered 401: {}",
            message(&answer)
        ))),
        _ => Err(HostingError::Refused(format!(
            "{method} {path} answered {}: {}",
            answer.status,
            message(&answer)
        ))),
    }
}

fn transient(method: &str, path: &str, answer: &Answer) -> HostingError {
    HostingError::Transient(format!(
        "{method} {path} answered {}: {}",
        answer.status,
        message(answer)
    ))
}

fn message(answer: &Answer) -> String {
    match serde_json::from_slice::<Value>(&answer.body) {
        Ok(value) => {
            let mut text = value["message"].as_str().unwrap_or_default().to_string();
            if let Some(errors) = value["errors"].as_array() {
                for error in errors {
                    let detail = error["message"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| error.to_string());
                    text.push_str(&format!("; {detail}"));
                }
            }
            text
        }
        Err(_) => String::from_utf8_lossy(&answer.body)
            .chars()
            .take(200)
            .collect(),
    }
}

fn tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    // the log ends at the last error the hosting marks in it
    let end = lines
        .iter()
        .rposition(|line| line.contains("##[error]"))
        .map_or(lines.len(), |last| last + 1);
    let kept = lines[end.saturating_sub(LOG_LINES)..end].join("\n");
    let start = kept.len().saturating_sub(LOG_BYTES);
    let start = (start..=kept.len())
        .find(|index| kept.is_char_boundary(*index))
        .unwrap_or(kept.len());
    kept[start..].to_string()
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[test]
    fn an_answer_behind_a_proxy_and_a_continue_reads_the_last_response() {
        let raw = b"HTTP/1.1 200 Connection established\r\n\r\nHTTP/1.1 100 Continue\r\n\r\nHTTP/2 201\r\nx-ratelimit-remaining: 4999\r\n\r\n{\"number\":3}";
        let answer = parse(raw).unwrap();
        assert_eq!(answer.status, 201);
        assert_eq!(answer.header("X-RateLimit-Remaining"), Some("4999"));
        assert_eq!(answer.json().unwrap()["number"], 3);
    }

    fn answer(status: u16, headers: &[(&str, &str)]) -> Answer {
        Answer {
            status,
            headers: headers
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            body: br#"{"message":"API rate limit exceeded"}"#.to_vec(),
        }
    }

    fn judged_at(status: u16, headers: &[(&str, &str)]) -> Result<Answer, HostingError> {
        judged("GET", "/repos/o/r", answer(status, headers), 1_000)
    }

    fn said(status: u16, message: &str) -> Answer {
        Answer {
            body: json!({"message": message}).to_string().into_bytes(),
            ..answer(status, &[])
        }
    }

    #[test]
    fn a_spent_budget_waits_until_the_reset_the_hosting_names() {
        let primary = [
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "4600"),
        ];
        for status in [403, 429] {
            assert_eq!(
                judged_at(status, &primary).err(),
                Some(HostingError::Spent { resets_at: 4600 })
            );
        }
        // a secondary limit comes with requests left, and its message need not name a limit
        let secondary = [("retry-after", "90"), ("x-ratelimit-remaining", "12")];
        let secondary = Answer {
            headers: answer(403, &secondary).headers,
            ..said(403, "You have triggered an abuse detection mechanism.")
        };
        assert_eq!(
            judged("GET", "/repos/o/r", secondary, 1_000).err(),
            Some(HostingError::Spent { resets_at: 1090 })
        );
    }

    #[test]
    fn a_spent_budget_waits_until_its_reset_also_when_the_log_is_full() {
        // the test above once more, in a process that cannot write its standard error
        let name = "tests::a_spent_budget_waits_until_the_reset_the_hosting_names";
        let ran = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", name])
            .stderr(File::options().write(true).open("/dev/full").unwrap())
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(told.contains("test result: ok. 1 passed"), "{told}");
    }

    #[test]
    fn a_limit_that_names_no_time_to_come_is_a_spent_budget_for_a_minute() {
        let secondary = "You have exceeded a secondary rate limit. Please wait a few minutes.";
        for (status, message) in [(403, secondary), (429, "Rate limit exceeded")] {
            let answer = judged("GET", "/repos/o/r", said(status, message), 1_000);
            assert_eq!(answer.err(), Some(HostingError::Spent { resets_at: 1_060 }));
            // none, one that the clock of this machine has passed, one that is no number, and one past every clock
            for reset in [
                None,
                Some(("x-ratelimit-reset", "999")),
                Some(("retry-after", "Fri, 01 Jan 2100 00:00:00 GMT")),
                Some(("retry-after", "18446744073709551615")),
            ] {
                let mut headers = vec![("x-ratelimit-remaining", "0")];
                headers.extend(reset);
                assert_eq!(
                    judged_at(status, &headers).err(),
                    Some(HostingError::Spent { resets_at: 1_060 }),
                    "{status} {reset:?}"
                );
            }
        }
    }

    #[test]
    fn a_401_or_a_403_that_names_no_limit_is_refused_and_such_a_429_tried_again() {
        // every answer names the requests left and the reset
        let left = [
            ("x-ratelimit-remaining", "12"),
            ("x-ratelimit-reset", "4600"),
        ];
        let answered = |status| {
            let answer = Answer {
                headers: answer(status, &left).headers,
                ..said(status, "Resource not accessible by personal access token")
            };
            judged("GET", "/repos/o/r", answer, 1_000).err()
        };
        // the text alone: the stop of a step adds the advice to log in, which a cleanup cannot give
        let login = "GET /repos/o/r answered 401: Resource not accessible by personal access token";
        assert_eq!(answered(401), Some(HostingError::Login(login.into())));
        assert!(matches!(answered(403), Some(HostingError::Refused(_))));
        assert!(matches!(answered(429), Some(HostingError::Transient(_))));
    }

    #[test]
    fn a_merge_into_a_base_that_just_moved_is_tried_again_and_any_other_405_refused() {
        let merge = |message: &str| {
            judged("PUT", "/repos/o/r/pulls/1/merge", said(405, message), 1_000).err()
        };
        assert!(matches!(
            merge("Base branch was modified. Review and try the merge again."),
            Some(HostingError::Transient(_))
        ));
        assert!(matches!(
            merge("Merge commits are not allowed on this repository."),
            Some(HostingError::Refused(_))
        ));
    }

    #[test]
    fn a_redirect_is_a_refusal_by_the_hosting_unless_the_request_asks_for_one() {
        // a renamed repository answers a read with 301 and a write with 307
        let base = "/repos/old/api/git/ref/heads/release/logs";
        assert_eq!(
            judged("GET", base, said(301, "Moved Permanently"), 1_000).err(),
            Some(HostingError::Refused(format!(
                "GET {base} answered 301: Moved Permanently"
            )))
        );
        let merge = "/repos/old/api/pulls/7/merge";
        assert_eq!(
            judged("PUT", merge, said(307, "Temporary Redirect"), 1_000).err(),
            Some(HostingError::Refused(format!(
                "PUT {merge} answered 307: Temporary Redirect"
            )))
        );
        // the log of a job is answered with the address to download it from
        let located = answer(302, &[("location", "https://logs.example/1")]);
        let log = judged("GET", "/repos/o/r/actions/jobs/1/logs", located, 1_000);
        assert_eq!(
            log.ok().unwrap().header("location"),
            Some("https://logs.example/1")
        );
        // another request to the same part of the hosting is refused like the rest
        let runs = "/repos/old/api/actions/runs";
        assert!(judged("GET", runs, said(301, "Moved Permanently"), 1_000).is_err());
    }

    #[test]
    fn only_a_branch_that_is_gone_counts_as_deleted_among_the_refusals_of_a_deletion() {
        let path = "/repos/o/r/git/refs/heads/factory/main/w1";
        let answered = |message: &str| deleted(judged("DELETE", path, said(422, message), 1_000));
        assert_eq!(answered("Reference does not exist"), Ok(()));
        assert_eq!(
            answered("Cannot delete a protected branch"),
            Err(HostingError::Refused(format!(
                "DELETE {path} answered 422: Cannot delete a protected branch"
            )))
        );
    }

    #[test]
    fn a_base_holds_a_commit_that_is_not_ahead_of_it_and_none_that_the_hosting_does_not_know() {
        let path = "/repos/o/r/compare/release/1.0...1111";
        let answered = |status, body: &str| {
            let answer = Answer {
                body: body.into(),
                ..answer(status, &[])
            };
            held(judged("GET", path, answer, 1_000))
        };
        assert_eq!(answered(200, r#"{"ahead_by":0,"behind_by":2}"#), Ok(true));
        assert_eq!(answered(200, r#"{"ahead_by":1,"behind_by":0}"#), Ok(false));
        assert_eq!(answered(404, r#"{"message":"Not Found"}"#), Ok(false));
        assert!(matches!(
            answered(200, "{}"),
            Err(HostingError::Transient(_))
        ));
        assert!(matches!(
            answered(403, r#"{"message":"Forbidden"}"#),
            Err(HostingError::Refused(_))
        ));
    }

    #[test]
    fn a_branch_that_is_not_there_is_told_from_a_refusal_and_from_a_failure_that_passes() {
        let path = "/repos/o/r/git/ref/heads/factory/main/w1";
        let answered = |status, body: &str| {
            let answer = Answer {
                body: body.into(),
                ..answer(status, &[])
            };
            tip_of(judged("GET", path, answer, 1_000))
        };
        let found = r#"{"ref":"refs/heads/factory/main/w1","object":{"sha":"1111"}}"#;
        assert_eq!(answered(200, found), Ok(Some("1111".into())));
        assert_eq!(answered(404, r#"{"message":"Not Found"}"#), Ok(None));
        assert!(matches!(
            answered(403, r#"{"message":"Forbidden"}"#),
            Err(HostingError::Refused(_))
        ));
        for (status, body) in [(200, "{}"), (502, r#"{"message":"Bad Gateway"}"#)] {
            let failed = answered(status, body);
            assert!(
                matches!(failed, Err(HostingError::Transient(_))),
                "{failed:?}"
            );
        }
    }

    #[test]
    fn a_log_of_a_red_check_is_left_out_for_a_refusal_and_at_the_last_read_for_a_failure() {
        let path = "/repos/o/r/actions/jobs/1/logs";
        let signed = "https://logs.example/1?signature=s";
        let answered =
            |status, headers: &[(&str, &str)]| judged("GET", path, answer(status, headers), 1_000);
        let located = || answered(302, &[("location", signed)]);
        let read_at = |last, located, downloaded| {
            log_from(path, last, located, |location| {
                assert_eq!(location, signed);
                downloaded
            })
        };
        let read = |located, downloaded| read_at(false, located, downloaded);
        let sentence = |said: &str| Ok(format!("(the log of this job {said})"));

        let log = Answer {
            body: b"FAIL exists\n".to_vec(),
            ..answer(200, &[])
        };
        assert_eq!(read(located(), Ok(log)), Ok("FAIL exists".into()));
        assert_eq!(
            read(answered(410, &[]), Ok(answer(200, &[]))),
            sentence("could not be read")
        );
        // an address that leads on is not followed
        for status in [302, 403, 404] {
            assert_eq!(
                read(located(), Ok(answer(status, &[]))),
                sentence("could not be downloaded")
            );
        }
        let forged = answered(302, &[("location", "https://logs.example/\u{1b}")]);
        assert_eq!(
            read(forged, Ok(answer(200, &[]))),
            sentence("has an address that was refused")
        );

        // what passes by itself is asked for again, and no message holds the signed address
        let failed = |problem: &str| Err(HostingError::Transient(problem.into()));
        let down = format!("GET {path} answered 503: API rate limit exceeded");
        assert_eq!(
            read(answered(503, &[]), Ok(answer(200, &[]))),
            failed(&down)
        );
        assert_eq!(read(located(), Ok(answer(503, &[]))), failed(&down));
        let cut = "the hosting was not reached: timeout";
        let unreached = || Err(HostingError::Transient(cut.into()));
        assert_eq!(read(located(), unreached()), failed(cut));
        let spent = [
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "4600"),
        ];
        let waits = || Err(HostingError::Spent { resets_at: 4600 });
        assert_eq!(read(answered(403, &spent), Ok(answer(200, &[]))), waits());
        // the host of the logs, asked without the login, says nothing of the requests left to it
        let limited = || Ok(answer(429, &spent));
        let busy = format!("GET {path} answered 429: API rate limit exceeded");
        assert_eq!(read(located(), limited()), failed(&busy));

        // nothing asks again after the last read, which only the budget holds up
        let last = |located, downloaded| read_at(true, located, downloaded);
        assert_eq!(
            last(answered(503, &[]), Ok(answer(200, &[]))),
            sentence("could not be read")
        );
        for downloaded in [unreached(), Ok(answer(503, &[])), limited()] {
            assert_eq!(
                last(located(), downloaded),
                sentence("could not be downloaded")
            );
        }
        assert_eq!(last(answered(403, &spent), Ok(answer(200, &[]))), waits());
    }

    #[test]
    fn the_section_of_a_red_commit_status_holds_its_address_and_its_description() {
        let status = json!({
            "context": "ci/deploy",
            "state": "failure",
            "target_url": "https://ci.example/builds/1",
            "description": "The deployment failed",
        });
        assert_eq!(
            status_section("ci/deploy", &status),
            "## ci/deploy (failure)\n\nhttps://ci.example/builds/1\nThe deployment failed\n\n"
        );
    }

    #[test]
    fn a_red_check_run_names_the_job_of_its_log_and_a_red_commit_status_none() {
        let run = json!({"id": 202, "name": "test", "conclusion": "failure",
            "html_url": "https://hosting/job/202", "output": {"title": "2 failed"}});
        let section = "## test (failure)\n\nhttps://hosting/job/202\n2 failed\n\n".into();
        let job = Some(202);
        assert_eq!(red_check(&run), RedCheck { section, job });
        let status = json!({"id": 3, "context": "ci/deploy", "state": "failure"});
        assert_eq!(red_check(&status).job, None);
    }

    #[test]
    fn a_review_counts_as_what_it_decides_and_as_whose_it_is() {
        let said = |id: u64, state: &str, relation: &str| {
            json!({"id": id, "user": {"login": "jan"}, "state": state,
                "author_association": relation, "body": "Name it.\r\n\r\nOr drop it.\r\n"})
        };
        let mut gone = said(6, "CHANGES_REQUESTED", "NONE");
        gone["user"] = Value::Null;
        gone["body"] = Value::Null;
        let mut forged = said(7, "CHANGES_REQUESTED", "OWNER");
        forged["user"]["login"] = json!("eve\n# api\u{1b}[2J");
        let listed = [
            said(1, "CHANGES_REQUESTED", "COLLABORATOR"),
            said(2, "APPROVED", "MEMBER"),
            // neither decides anything
            said(3, "COMMENTED", "OWNER"),
            said(4, "PENDING", "OWNER"),
            said(5, "DISMISSED", "CONTRIBUTOR"),
            gone,
            forged,
        ];
        let review = |id, reviewer: &str, requests_changes, trusted, text: &str| Review {
            id,
            reviewer: reviewer.into(),
            requests_changes,
            trusted,
            text: text.into(),
        };
        let text = "Name it.\n\nOr drop it.";
        assert_eq!(
            reviews_of(&listed),
            [
                review(1, "jan", true, true, text),
                review(2, "jan", false, true, text),
                review(5, "jan", false, false, text),
                review(6, "ghost", true, false, ""),
                review(7, "eve\\u{a}# api\\u{1b}[2J", true, true, text),
            ]
        );
    }

    #[test]
    fn a_comment_of_a_review_names_its_file_and_its_line_where_it_has_one() {
        let said = |of: Value| {
            let mut comment = json!({"pull_request_review_id": 5, "path": "src/a b.rs",
                "body": "Name it.", "subject_type": "line", "line": 12, "original_line": 10});
            comment
                .as_object_mut()
                .unwrap()
                .extend(of.as_object().unwrap().clone());
            comment
        };
        let listed = [
            said(json!({})),
            // the line changed since
            said(json!({"line": null})),
            said(json!({"subject_type": "file", "line": null, "original_line": 1})),
            said(json!({"path": "a\nb.rs", "body": "One.\r\nTwo."})),
            // of no review
            said(json!({"pull_request_review_id": null})),
        ];
        let comment = |path: &str, line, text: &str| ReviewComment {
            review: 5,
            path: path.into(),
            line,
            text: text.into(),
        };
        assert_eq!(
            comments_of(&listed),
            [
                comment("src/a b.rs", Some(12), "Name it."),
                comment("src/a b.rs", Some(10), "Name it."),
                comment("src/a b.rs", None, "Name it."),
                comment("a\\u{a}b.rs", Some(12), "One.\nTwo."),
            ]
        );
    }

    #[test]
    fn what_works_published_is_told_from_the_branches_of_others_and_from_what_is_older() {
        let reference = |name: &str| json!({"ref": name, "object": {"sha": "3f2a"}});
        let listed = [
            reference("refs/heads/factory/main/w6"),
            reference("refs/heads/factory/main-2/w7"),
            reference("refs/heads/factory/main"),
            json!({"ref": "refs/heads/factory/main/w8"}),
        ];
        assert_eq!(
            branches_of(&listed, "factory/main/"),
            [("factory/main/w6".to_string(), "3f2a".to_string())]
        );

        let since = "2026-12-01T10:15:00Z";
        let pull = |number: u64, branch: &str, from: Value, opened: &str| {
            json!({"number": number, "html_url": format!("https://hosting/{number}"),
                "created_at": opened, "head": {"ref": branch, "repo": from},
                "base": {"ref": "main", "repo": {"full_name": "owner/api"}}})
        };
        let own = || json!({"full_name": "owner/api"});
        let of_a_copy = json!({"full_name": "other/api"});
        let listed = [
            pull(9, "factory/main/w9", of_a_copy, "2026-12-01T10:15:02Z"),
            // of a copy that is gone
            pull(8, "factory/main/w8", Value::Null, "2026-12-01T10:15:02Z"),
            pull(7, "factory/other/w1", own(), "2026-12-01T10:15:01Z"),
            pull(6, "factory/main/w6", own(), since),
            pull(5, "factory/main/w5", own(), "2026-12-01T10:14:59Z"),
            json!({"number": 4}),
        ];
        let found = PublishedPullRequest {
            branch: "factory/main/w6".into(),
            number: 6,
            url: "https://hosting/6".into(),
            opened: since.into(),
        };
        assert_eq!(pulls_of(&listed, "factory/main/", since), [found]);
    }

    #[test]
    fn a_merged_closed_and_conflicting_pull_request_read_as_such() {
        let merged = json!({"number": 1, "state": "closed", "merged": true, "head": {"sha": "a"}});
        let closed = json!({"number": 1, "state": "closed", "merged": false, "head": {"sha": "a"}});
        let conflicting = json!({"number": 1, "state": "open", "mergeable": false, "head": {"sha": "a"},
                "updated_at": "2026-12-01T10:15:00Z"});
        assert_eq!(pull_of(&merged).unwrap().state, PullState::Merged);
        assert_eq!(pull_of(&closed).unwrap().state, PullState::Closed);
        assert_eq!(pull_of(&conflicting).unwrap().conflicts, Some(true));
        assert_eq!(
            pull_of(&conflicting).unwrap().updated,
            "2026-12-01T10:15:00Z"
        );

        // the hosting has `null` for no description
        for (body, read) in [(json!(null), ""), (json!("Two\r\nlines."), "Two\r\nlines.")] {
            let described = json!({"number": 1, "state": "open", "body": body});
            assert_eq!(pull_of(&described).unwrap().body, read);
        }
    }

    #[test]
    fn a_request_body_reaches_the_hosting_with_every_character_it_holds() {
        let letters = (0..0x180).filter_map(char::from_u32);
        let text: String = letters
            .chain(['\u{2028}', '\u{feff}', '\u{1f980}'])
            .collect();
        let body = json!({"title": text});
        let value = quoted_json(&body).unwrap();
        assert!(!value.contains(char::is_control), "{value:?}");
        // as curl reads it: a backslash gives the character after it
        let mut read = String::new();
        let mut letters = value.chars();
        while let Some(letter) = letters.next() {
            read.push(match letter {
                '\\' => letters.next().unwrap(),
                other => other,
            });
        }
        assert_eq!(serde_json::from_str::<Value>(&read).unwrap(), body);
    }

    #[test]
    fn a_config_value_cannot_break_out_of_its_quotes_or_its_line() {
        assert_eq!(quoted(r#"a"b\c"#).unwrap(), r#"a\"b\\c"#);
        for forged in ["a\nheader = x", "a\rb", "a\0b"] {
            assert!(quoted(forged).is_err(), "{forged:?}");
        }
    }

    fn hosted(slug: &str, branch: &str) -> HostedRepository {
        HostedRepository {
            name: "api".into(),
            slug: slug.into(),
            base: "main".into(),
            branch: branch.into(),
        }
    }

    #[test]
    fn only_a_plain_address_and_a_ref_name_enter_a_request_and_both_are_encoded() {
        let plain = checked(&hosted("owner/api.rs", "factory/run-1-w1")).unwrap();
        assert_eq!(plain.slug, "owner/api.rs");
        assert_eq!(plain.branch, "factory/run-1-w1");
        assert_eq!(encoded("owner:factory/w1"), "owner%3Afactory%2Fw1");
        let odd = checked(&hosted("owner/api", "fix#12/a&state=x%2e+ż")).unwrap();
        assert_eq!(odd.branch, "fix%2312/a%26state%3Dx%252e%2B%C5%BC");
        for slug in ["owner", "owner/api/x", "../api", "owner/a?b", "owner/a b"] {
            assert!(checked(&hosted(slug, "factory/w1")).is_err(), "{slug}");
        }
        for branch in [
            "", "-x", "a..b", "a//b", "a/.b", "a.lock", "a@{1", "a?b", "a b",
        ] {
            assert!(checked(&hosted("owner/api", branch)).is_err(), "{branch}");
        }
        assert!(commit_id("1111111111111111111111111111111111111111").is_ok());
        assert!(commit_id("HEAD").is_err());
    }

    fn run(status: &str, conclusion: Option<&str>) -> Value {
        json!({"name": "build", "status": status, "conclusion": conclusion})
    }

    fn done(conclusion: &str) -> Value {
        run("completed", Some(conclusion))
    }

    fn status(state: &str) -> Value {
        json!({"context": "ci/deploy", "state": state})
    }

    #[test]
    fn checks_are_judged_only_when_every_run_was_listed_and_every_check_ended() {
        let queued = run("queued", None);
        assert!(matches!(
            seen(&[done("success")], Some(2), &[]),
            Seen::Pending
        ));
        assert!(matches!(seen(&[done("success")], None, &[]), Seen::Pending));
        assert!(matches!(
            seen(&[done("success"), queued], Some(2), &[]),
            Seen::Pending
        ));
        assert!(matches!(
            seen(&[done("success")], Some(1), &[status("pending")]),
            Seen::Pending
        ));
        assert!(matches!(seen(&[], Some(0), &[]), Seen::Unlisted));
        assert!(matches!(seen(&[], None, &[]), Seen::Unlisted));
        assert_eq!(
            seen(
                &[done("success"), done("skipped"), done("neutral")],
                Some(3),
                &[status("success")]
            ),
            Seen::Green
        );
        assert_eq!(seen(&[], Some(0), &[status("success")]), Seen::Green);
    }

    #[test]
    fn red_no_result_and_green_come_from_check_runs_and_commit_statuses_alike() {
        let runs = [done("failure"), done("timed_out"), done("success")];
        let failed = [status("failure")];
        assert_eq!(
            seen(&runs, Some(3), &failed),
            Seen::Red(vec![&runs[0], &runs[1], &failed[0]])
        );
        let runs = [
            done("cancelled"),
            done("action_required"),
            done("stale"),
            done("something-new"),
        ];
        assert_eq!(
            seen(&runs, Some(4), &[status("error")]),
            Seen::NoResult(
                "build cancelled, build action_required, build stale, build something-new, ci/deploy error"
                    .into()
            )
        );
        // red wins over no result
        assert_eq!(
            seen(&runs[..1], Some(1), &failed),
            Seen::Red(vec![&failed[0]])
        );
    }

    #[test]
    fn a_log_keeps_no_more_than_its_last_20_000_bytes() {
        let kept = tail(&format!(
            "{}é{}",
            "x".repeat(10_000),
            "y".repeat(LOG_BYTES - 1)
        ));
        assert_eq!(kept, "y".repeat(LOG_BYTES - 1), "cut at a whole character");
    }

    #[test]
    fn a_log_keeps_its_last_lines() {
        let log: String = (0..200).map(|line| format!("line {line}\n")).collect();
        let kept = tail(&log);
        assert!(kept.starts_with("line 120"));
        assert!(kept.ends_with("line 199"));
    }

    #[test]
    fn a_log_ends_at_the_last_error_the_hosting_marks_in_it() {
        let mut log: String = (0..200).map(|line| format!("line {line}\n")).collect();
        log.push_str("Z ##[error]the test failed\n");
        log.push_str("Z ##[error]Process completed with exit code 1.\n");
        log.push_str("Z Post job cleanup.\n");
        let kept = tail(&log);
        assert!(kept.starts_with("line 122"), "{kept}");
        assert!(
            kept.ends_with("Z ##[error]Process completed with exit code 1."),
            "{kept}"
        );
    }
}
