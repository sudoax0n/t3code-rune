//! A pull request as the server would describe it.

use serde_json::{Value, json};
use t3_core::{App, EnvironmentId};

pub const URL: &str = "https://github.com/acme/atlas/pull/482";

const BODY: &str = "## What changed\n\nSearch now uses the workspace index. Renamed and deleted files \
appear in results immediately.\n\n## Performance\n\n| Search | Before | After |\n| --- | --- | --- |\n\
| First | 420 ms | 11 ms |\n| Repeat | 380 ms | 3 ms |\n";

pub fn seed(app: &mut App, environment: &EnvironmentId) {
    let person = |login: &str| json!({ "login": login, "name": null, "avatarUrl": null });
    let actions = json!(["merge", "close", "update-branch"]);
    let verdicts = json!(["comment", "approve", "request-changes"]);
    let detail = json!({
        "provider": "github",
        "capabilities": {
            "diff": true, "comment": true, "actions": actions, "mergeMethods": ["squash"],
            "deleteBranch": true, "updateMethods": ["merge"], "reactions": true,
            "review": { "inlineComment": true, "reply": true, "resolve": true, "verdicts": verdicts },
            "reviewers": { "request": true, "listCandidates": true, "searchCandidates": true },
            "edit": { "changeRequest": true, "comment": true, "maintainerEdits": true },
            "stacks": false, "stackActions": false, "stackAutoMerge": false,
            "labels": true, "artifacts": true
        },
        "viewerPermissions": {
            "stackRebase": false, "actions": actions, "comment": true, "resolve": true,
            "verdicts": verdicts, "requestReviewers": true, "updateMethods": ["merge"],
            "labels": true, "editChangeRequest": true, "maintainerEdits": true,
            "approvalAdvisory": false
        },
        "projectId": "atlas", "workspaceRoot": "/work/atlas", "repository": "acme/atlas",
        "number": 482, "title": "Reuse the file index for faster workspace search",
        "body": BODY, "url": URL, "author": person("mira"), "state": "open", "isDraft": false,
        "mergeability": "mergeable", "additions": 86, "deletions": 19, "changedFiles": 3,
        "headBranch": "feat/search", "headRepositoryNameWithOwner": "acme/atlas",
        "headSha": "4f1c2a9e77", "baseBranch": "main",
        "createdAt": "2026-12-21T09:10:00Z", "updatedAt": "2026-12-24T18:40:00Z",
        "mergedAt": null, "mergedBy": null, "closedAt": null,
        "reviewers": [person("jonas"), person("priya")],
        "labels": [{ "name": "search", "color": "1d76db" }, { "name": "needs docs", "color": "fbca04" }],
        "checks": [],
        "mergeCapabilities": { "merge": false, "squash": true, "rebase": false, "fast-forward": false },
        "viewer": "sam", "baseComparison": "up-to-date", "behindBy": null,
        "autoMergeEnabled": false, "autoMergeMethod": null, "mergeQueue": null,
        "workflowApprovalsRequired": null, "reviewDecision": "approved",
        "maintainerCanModify": true, "visibility": "private"
    });
    let activity = json!({
        "currentApprovers": null, "author": person("mira"), "reviewers": null, "comments": [],
        "commits": [], "events": []
    });
    let threads = json!({ "threads": [] });
    t3_pr_detail::seed(app, environment, URL, [detail, activity, Value::Null, threads]);
}
