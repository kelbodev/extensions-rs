// Anteprima Swagger/OpenAPI: il file viene letto nel browser, nessuna chiamata al backend
import { CDN, ScriptError, loadScript, loadCss, parseSpec } from './addon.js';

let lastError = null; // ultimo errore mostrato, ritradotto al cambio di lingua

function showError(ctx, e) {
  lastError = e;
  const box = ctx.root.querySelector('[data-role="error"]');
  box.hidden = !e;
  if (!e) return;
  const detail = e instanceof ScriptError ? ctx.t('error.script', { url: e.url }) : e.message;
  box.textContent = ctx.t('error.load', { error: detail });
}

export default {
  languageChanged(ctx) {
    if (lastError) showError(ctx, lastError);
  },

  mount(ctx) {
    const el = role => ctx.root.querySelector(`[data-role="${role}"]`);

    const input = ctx.sidebar.querySelector('[data-role="file"]');
    input.addEventListener('change', async () => {
      const file = input.files[0];
      if (!file) return;
      ctx.sidebar.querySelector('[data-role="file-info"]').innerHTML = `${ctx.ui.icon('file-code')} ${ctx.ui.esc(file.name)}`;
      input.value = ''; // permette di ricaricare lo stesso file

      el('empty').hidden = true;
      showError(ctx, null);
      const host = el('host');
      host.hidden = false;
      host.innerHTML = '';

      try {
        loadCss(CDN.swaggerCss);
        await loadScript(CDN.swaggerBundle);
        await loadScript(CDN.swaggerPreset);
        const spec = await parseSpec(await file.text());
        window.SwaggerUIBundle({
          spec,
          domNode: host,
          presets: [window.SwaggerUIBundle.presets.apis, window.SwaggerUIStandalonePreset],
          layout: 'StandaloneLayout',
          deepLinking: true,
          defaultModelsExpandDepth: 1,
          defaultModelExpandDepth: 1,
          validatorUrl: null, // niente badge da validator.swagger.io (bloccato dalla CSP)
        });
      } catch (e) {
        host.hidden = true;
        showError(ctx, e);
      }
    });
  },
};
