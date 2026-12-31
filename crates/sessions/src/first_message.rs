use std::path::{Path, PathBuf};

pub const REMINDER: &str = "Your turn ended and the result file is missing. If you started anything in the background, wait for it in this turn. Write the result file as your first message says; the step ends only with it.";

#[derive(Clone)]
pub struct SessionRepository {
    pub name: String,
    pub writable: bool,
    // whether it is only read since its pull request was merged
    pub merged: bool,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillDelivery {
    NotDelivered,
    Discovered,
    At(PathBuf),
}

pub struct FirstMessage<'a> {
    pub work: &'a str,
    pub step: &'a str,
    pub visit: u32,
    pub request: &'a str,
    pub folder: &'a Path,
    // each read-only input with one word or two for its kind
    pub inputs: &'a [(PathBuf, &'a str)],
    pub note: Option<&'a str>,
    pub skill: Option<&'a str>,
    pub skill_delivery: SkillDelivery,
    pub repositories: &'a [SessionRepository],
    // the one of the work, on which alone a commit is handed over
    pub branch: &'a str,
    pub result_file: &'a Path,
    // whether the step may end with a list of child works
    pub child_works: bool,
    pub interrupted: Option<&'a str>,
    // whether what the session before left is still there
    pub kept: bool,
    pub reason: Option<&'a str>,
    pub answered: &'a [String],
}

impl FirstMessage<'_> {
    pub fn text(&self) -> String {
        let mut text = format!(
            "You run the step {} of the work {}, visit {}.\n",
            self.step, self.work, self.visit
        );
        if let Some(reason) = self.interrupted {
            text.push_str(&format!("This step was interrupted: {reason}."));
            text.push_str(match self.kept {
                true => " The files under steps/ in the work folder and the repositories that the interrupted session could write to are as it left them.\n",
                false => "\n",
            });
        }
        if let Some(reason) = self.reason {
            text.push_str(&format!(
                "Why this run of the step began: {}\n",
                reason.trim_end()
            ));
        }
        if !self.answered.is_empty() {
            text.push_str("This step already asked the owner the questions below, in this order, and the owner answered. They are settled: do not ask them again.\n");
            for answered in self.answered {
                text.push_str(&format!("{}\n", answered.trim_end()));
            }
            // a fresh start says above which session left them
            if self.interrupted.is_none() && self.kept {
                text.push_str("The work folder and the repositories that the session which asked could write to are as it left them, with its unfinished work.\n");
            }
        }
        text.push_str(&format!("\nRequest:\n{}\n\n", self.request.trim_end()));
        text.push_str(&format!("Work folder: {}\n", self.folder.display()));
        text.push_str("Write the files this step leaves under steps/ in the work folder. The files under factory/ are read-only for you; changes to them are lost.\n");
        text.push_str("Read-only inputs:\n");
        for (input, kind) in self.inputs {
            text.push_str(&format!("  {} ({kind})\n", input.display()));
        }
        if let Some(note) = self.note {
            text.push_str(&format!("Note of this step: {note}\n"));
        }
        match (self.skill, &self.skill_delivery) {
            (None, _) => text.push_str("Skill: none\n"),
            (Some(skill), SkillDelivery::NotDelivered) => text.push_str(&format!("Skill: {skill}\n")),
            (Some(skill), SkillDelivery::Discovered) => text.push_str(&format!(
                "Skill: {skill}\nThe skill {skill} is installed where you discover skills; use it for this step.\n"
            )),
            (Some(skill), SkillDelivery::At(directory)) => text.push_str(&format!(
                "Skill: {skill}\nRead the skill at {} before you start, and follow it.\n",
                directory.join(skill).join("SKILL.md").display()
            )),
        }
        for repository in self.repositories {
            let access = match repository.writable {
                true => format!("write, only commits on the branch {} pass", self.branch),
                // whoever lacks a change there cannot tell the cause from the mode alone
                false if repository.merged => "read-only, since its pull request was merged; a further change there needs a question to the owner and goes into a new work".into(),
                false => "read-only".into(),
            };
            text.push_str(&format!(
                "Repository {} ({access}): {}\n",
                repository.name,
                repository.path.display()
            ));
        }
        text.push_str("In a repository only committed work passes to the next step; uncommitted changes and new untracked files are removed before the next step.\n");
        text.push_str("A question to the owner ends this session and a fresh session gets the answer, so ask and do nothing more, and leave in the repositories the changes that are to last.\n");
        text.push_str(&format!("Result file: {}\n", self.result_file.display()));
        text.push_str(concat!(
            "Write the result file last, as one JSON object: ",
            r#"{"verdict":"passed"}, "#,
            r#"{"verdict":"passed","report":"steps/<file>"}, "#,
            r#"{"verdict":"not-passed","report":"steps/<file>"}, "#,
            r#"{"verdict":"question","questions":[{"question":"<question>","recommendation":"<answer you recommend>"}]} or "#,
            r#"{"verdict":"flow-proposal","report":"steps/<file>"}."#,
            "\n"
        ));
        if self.child_works {
            text.push_str(concat!(
                "This step may end with a list of child works, each with its request: ",
                r#"{"verdict":"child-works","children":[{"request":"<request>"},{"request":"<request>"}]}."#,
                "\n"
            ));
        }
        text.push_str("If you cannot do what the step asks, do not pass it: end with a question to the owner and say what stopped you.\n");
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_work_folder_the_result_file_and_the_interruption() {
        let repositories = [("api", true), ("web", false)].map(|(name, writable)| {
            let path = Path::new("/state/works/w1/repositories").join(name);
            SessionRepository {
                name: name.into(),
                writable,
                merged: false,
                path,
            }
        });
        let inputs = [
            (
                PathBuf::from("/state/works/w1/inputs/standing-answers.md"),
                "standing answers",
            ),
            (
                PathBuf::from("/state/works/w1/folder/factory/answers/1.md"),
                "answer",
            ),
        ];
        // one that is closed for the work since its pull request was merged
        let mut closed = repositories.clone();
        closed[1].merged = true;
        let answered = [
            "Question: hello.txt or hi.txt?\n\nAnswer: hello.txt\n".to_string(),
            "Question: hello or hi?\n\nAnswer: hi\n".to_string(),
        ];
        let mut start = FirstMessage {
            work: "w1",
            step: "Build",
            visit: 2,
            request: "Add price alerts.\n",
            folder: Path::new("/state/works/w1/folder"),
            inputs: &inputs,
            note: Some("Follow the plan of w0."),
            skill: Some("executing-plans"),
            skill_delivery: SkillDelivery::At(PathBuf::from("/factory/skills")),
            repositories: &repositories,
            branch: "factory/main/w1",
            result_file: Path::new("/state/works/w1/result.json"),
            child_works: false,
            interrupted: Some("the session exited with status 3"),
            kept: true,
            reason: Some(
                "The owner did not pass the consent step Approve and remarked:\nNo emoji.\n",
            ),
            answered: &answered,
        };
        let message = start.text();
        for line in [
            "You run the step Build of the work w1, visit 2.",
            "This step was interrupted: the session exited with status 3. The files under steps/ in the work folder and the repositories that the interrupted session could write to are as it left them.\n",
            "Add price alerts.",
            "Work folder: /state/works/w1/folder",
            "Why this run of the step began: The owner did not pass the consent step Approve and remarked:\nNo emoji.\n",
            "They are settled: do not ask them again.\nQuestion: hello.txt or hi.txt?\n\nAnswer: hello.txt\nQuestion: hello or hi?\n\nAnswer: hi\n",
            "  /state/works/w1/inputs/standing-answers.md (standing answers)",
            "  /state/works/w1/folder/factory/answers/1.md (answer)\nNote of this step: Follow the plan of w0.\nSkill: executing-plans\n",
            "A question to the owner ends this session and a fresh session gets the answer, so ask and do nothing more",
            "\nIf you cannot do what the step asks, do not pass it: end with a question to the owner and say what stopped you.\n",
            "Read the skill at /factory/skills/executing-plans/SKILL.md before you start",
            "\nRepository api (write, only commits on the branch factory/main/w1 pass): /state/works/w1/repositories/api\nRepository web (read-only): /state/works/w1/repositories/web\nIn a repository only committed work passes to the next step;",
            "Result file: /state/works/w1/result.json",
            r#"Write the result file last, as one JSON object: {"verdict":"passed"}, {"verdict":"passed","report":"steps/<file>"}, {"verdict":"not-passed","report":"steps/<file>"}, {"verdict":"question","questions":[{"question":"<question>","recommendation":"<answer you recommend>"}]} or {"verdict":"flow-proposal","report":"steps/<file>"}."#,
        ] {
            assert!(message.contains(line), "{line} missing from {message}");
        }

        // directly after the sentence on the result file, and every other message stays as it is
        let result_file = r#"{"verdict":"flow-proposal","report":"steps/<file>"}."#;
        let (before, after) = message.split_once(&format!("{result_file}\n")).unwrap();
        start.child_works = true;
        assert_eq!(
            start.text(),
            format!(
                "{before}{result_file}\n{}\n{after}",
                r#"This step may end with a list of child works, each with its request: {"verdict":"child-works","children":[{"request":"<request>"},{"request":"<request>"}]}."#
            )
        );
        start.child_works = false;

        let as_asked = "The work folder and the repositories that the session which asked could write to are as it left them, with its unfinished work.\n";
        assert!(!message.contains(as_asked), "{message}");
        start.interrupted = None;
        let message = start.text();
        assert!(
            message.contains(&format!("Answer: hi\n{as_asked}")),
            "{message}"
        );

        start.repositories = &closed;
        assert_eq!(
            start.text(),
            message.replace(
                "\nRepository web (read-only): ",
                "\nRepository web (read-only, since its pull request was merged; a further change there needs a question to the owner and goes into a new work): "
            )
        );

        start.kept = false;
        assert!(!start.text().contains(as_asked));
        start.interrupted = Some("the session exited with status 3");
        let message = start.text();
        let interrupted =
            "This step was interrupted: the session exited with status 3.\nWhy this run";
        assert!(message.contains(interrupted), "{message}");
        assert!(!message.contains(as_asked), "{message}");
    }
}
