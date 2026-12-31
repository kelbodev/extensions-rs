// Add-on del Git incluso (punto "commit-message"): il messaggio di commit parte dalla chiave della
// issue del branch ("SHOP-42 "), solo nei progetti collegati a Jira e con la chiave del loro progetto Jira
export default {
  activate(ctx, git) {
    git.addCommitPrefix(async ({ project }) => {
      const r = await ctx.api.get(`/projects/${encodeURIComponent(project)}`);
      const key = r?.settings ? r.git?.key : null;
      if (!key) return '';
      const own = r.settings.key;
      return !own || key.startsWith(`${own}-`) ? `${key} ` : '';
    });
  },
};
