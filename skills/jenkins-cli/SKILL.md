---
name: jenkins-cli
description: >
  Operate Jenkins with the jenkins-cli binary: trigger builds, wait for them,
  read logs and test results, find why a build failed, rerun or cancel builds.
  Use when a task mentions Jenkins, a Jenkins job, build or pipeline, or a
  Jenkins URL.
---

# jenkins-cli

Install: `curl -fsSL https://raw.githubusercontent.com/jatinbansal1998/jenkins-cli/main/install | bash`
or `brew install jatinbansal1998/tap/jenkins-cli`.

## Rules

- Pass `--json` (or `--jsonl` for `logs`). The result is one document:
  `{ok, command, data}` or `{ok: false, error: {code, message, hints, details?}}`.
  Follow `error.hints` before trying anything else.
- Credentials: for public/unauthenticated controllers, skip `auth status` and
  run read-only commands directly with a positional Jenkins build, job, or
  queue URL (`jenkins-cli wait <url> --json`, `jenkins-cli logs <url> --failed`),
  `--url <base>`, or `--build-url`/`--job-url`/`--queue-url` (a matching saved
  profile is selected automatically; unmatched URLs run anonymously without
  sending other profiles' credentials). For authenticated controllers, writes,
  or if an anonymous read fails with `JENKINS_AUTH_ERROR` /
  `JENKINS_LOGIN_REDIRECT`, run `jenkins-cli auth status --json` and ask the
  user to run `jenkins-cli auth login` on `CREDENTIALS_MISSING`. Never put a
  token on the command line.
- Pass a Jenkins job/build/queue URL directly as the positional target, or use
  the exact job name from `list --search <text> --json`. `JOB_AMBIGUOUS` lists
  the candidates in `error.details.candidates`.
- Writes (`build`, `cancel`, `annotate`, `replay`, `input approve`,
  `job config --apply`, `job create`) change the controller. Do them only when
  the user asked. If a build trigger fails with a timeout, check `status`
  before triggering again: the build may already be queued.
- `PROFILE_PROTECTED` (exit 5) means the user marked the profile read-only.
  Ask before adding `--confirm-protected`.
- Run `jenkins-cli help --json` for every command and flag.

## Recipes

```bash
# Inspect or wait on any build, job, or queue URL directly (auto-detects kind + profile/anonymous)
jenkins-cli wait https://jenkins.example.com/job/api/42/ --json
jenkins-cli logs https://jenkins.example.com/job/api/42/ --failed --plain --max-bytes 64KB

# What ran, did it pass, which stage failed, which commits shipped
jenkins-cli history --job api --limit 10 --json

# Why did the last build fail (diff against previous build, plus top 5 slowest)
jenkins-cli logs --job api --failed --plain --max-bytes 64KB
jenkins-cli tests --job api --failed --diff --slowest 5 --json

# Download build artifacts with a structured JSON receipt
jenkins-cli artifacts --job api --download --dest ./out --json

# Search a log without reading all of it
jenkins-cli logs --job api --build 42 --grep 'ERROR|Exception' --context 3 --plain --max-lines 200

# Resolve or open a build's Jenkins page, console log, or test report
jenkins-cli open --job api --build 42 --logs --json

# Trigger a build and wait for the result (exit code follows the build result;
# add --stop-on-input to exit 10 when a Pipeline pauses at an input gate)
jenkins-cli build api --branch main --param ENV=staging --watch --json

# Trigger a build and stream its live console logs
jenkins-cli build api --branch main --logs

# Rerun the last failed build, or restart a Declarative Pipeline from a stage
jenkins-cli build api --rerun --json
jenkins-cli build api --build 42 --from-stage Deploy --watch --json

# Pin a build and tag it with a display name and description
jenkins-cli annotate --job api --build 42 --keep --name "v2.1.0" --description "Prod release" --json

# Cancel every running and queued build for a job
jenkins-cli cancel api --all --json

# Check a Declarative Jenkinsfile before pushing it (exit 1: errors, with line and column when Jenkins gives them)
jenkins-cli lint Jenkinsfile --json
```

`--build` takes a number or `lastSuccessful`, `lastStable`, `lastFailed`,
`lastCompleted`. Without it, commands use the latest build.

## Exit codes

`0` ok · `1` build `FAILURE`, `lint` errors, or other error · `2` usage · `3` auth ·
`4` not found · `5` protected profile · `6` Jenkins unreachable or HTTP error ·
`7` `UNSTABLE` · `8` aborted · `9` `NOT_BUILT` · `10` paused for input (`--stop-on-input`) · `124` `wait --timeout` elapsed.
