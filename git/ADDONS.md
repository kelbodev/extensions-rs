# Git add-ons

The Git section (`git`) is a host for **add-ons** (`git` ≥ 1.3): extensions that propose the start of the commit message. The general contract is in Kelbo's docs/EXTENSIONS.md → Add-ons; this file is the API the Git section offers.

```json
"addon": { "host": "git", "version": ">=1.3", "js": "addon.js", "points": ["commit-message"], "optional": true }
```

## Points

| Point | What |
|---|---|
| `commit-message` | The proposed start of the commit message for the current branch |

## Host API (`activate(ctx, host)`)

| Member | |
|---|---|
| `version` | Version of the Git extension |
| `addCommitPrefix(fn)` | `fn({ project, branch })` returns (or resolves to) the text the message should start with, or an empty string. Asked once per project and branch (again after the section's Refresh); the first add-on with a text wins. The text goes in the message field only when it is empty or still holds the previous proposal; errors are ignored |

## Example

```js
// addon.js of Jira: the key of the branch's issue, e.g. "SHOP-42 "
export default {
  activate(ctx, git) {
    git.addCommitPrefix(async ({ project }) => {
      const r = await ctx.api.get(`/projects/${encodeURIComponent(project)}`);
      return r.git?.key ? `${r.git.key} ` : '';
    });
  },
};
```
