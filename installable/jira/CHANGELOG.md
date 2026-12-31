# Changelog

All notable changes to the `jira` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `jira@<version>`.

## [Unreleased]

## [1.1.0] - 2026-12-31

### Added
- The commit message in the built-in Git section starts with the key of the branch's issue (`SHOP-42 `), in the projects linked to Jira and only for keys of their Jira project: an optional add-on of Git (`git` ≥ 1.3, Kelbo 3.0.0-beta.9). The key can be edited or removed before committing.

## [1.0.0] - 2026-12-31

### Added
- First version, Kelbo 3 only (an executable in Rust; requests on the page's WebSocket).
- Jira Cloud sites (`https://<name>.atlassian.net`) with email and API token; the token is encrypted with the master password and never reaches the page. Test of the connection.
- Each Kelbo project linked to a site and a Jira project key (or a JQL filter), with the branch name pattern (`{key}`, `{title}`), the main branch and the names of the start and done transitions.
- Issues assigned to me and unassigned ones (open only), "Assign to me", issue detail with description and comments as text, transitions, "Open in Jira".
- Start work: creates the branch (or switches to it), assigns the issue to me and applies the start transition; the issue key is read back from the current branch.
- Comments, with links to the branch and the pull request on GitHub, GitLab or Bitbucket; time spent (worklog).
- Branches merged into the main branch, or gone from the remote, whose issue is still open: close the issue with the done transition, or ignore it.
- MCP tool `jira_issue` (read only): an issue with description and comments.
