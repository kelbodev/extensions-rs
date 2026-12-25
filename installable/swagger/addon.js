// Add-on dell'editor (punto "preview"): anteprima OpenAPI dei file .yaml/.json aperti, aggiornata
// mentre si scrive. Qui anche il caricamento di Swagger UI, usato dal pannello (view.js)

// Librerie da CDN con hash SRI (verificati contro api.cdnjs.com). Se si cambia
// versione vanno aggiornati anche gli hash.
const CDNJS = 'https://cdnjs.cloudflare.com/ajax/libs';
export const CDN = {
  swaggerCss:    { url: `${CDNJS}/swagger-ui/5.17.14/swagger-ui.min.css`,                   sri: 'sha512-+9UD8YSD9GF7FzOH38L9S6y56aYNx3R4dYbOCgvTJ2ZHpJScsahNdaMQJU/8osUiz9FPu0YZ8wdKf4evUbsGSg==' },
  swaggerBundle: { url: `${CDNJS}/swagger-ui/5.17.14/swagger-ui-bundle.min.js`,             sri: 'sha512-7ihPQv5ibiTr0DW6onbl2MIKegdT6vjpPySyIb4Ftp68kER6Z7Yiub0tFoMmCHzZfQE9+M+KSjQndv6NhYxDgg==' },
  swaggerPreset: { url: `${CDNJS}/swagger-ui/5.17.14/swagger-ui-standalone-preset.min.js`,  sri: 'sha512-UrYi+60Ci3WWWcoDXbMmzpoi1xpERbwjPGij6wTh8fXl81qNdioNNHExr9ttnBebKF0ZbVnPlTPlw+zECUK1Xw==' },
  jsYaml:        { url: `${CDNJS}/js-yaml/4.1.0/js-yaml.min.js`,                            sri: 'sha512-CSBhVREyzHAjAFfBlIBakjoRUKp5h7VSweP0InR/pAJyptH7peuhCsqAI/snV+TwZmXZqoUklpXp6R6wMnYf5Q==' },
};

// Errore di caricamento con l'URL: il messaggio è tradotto da chi lo mostra
export class ScriptError extends Error {
  constructor(url) { super(url); this.url = url; }
}

const loading = new Map();
export function loadScript({ url, sri }) {
  if (loading.has(url)) return loading.get(url);
  const p = new Promise((resolve, reject) => {
    const s = document.createElement('script');
    s.src = url;
    s.integrity = sri;
    s.crossOrigin = 'anonymous';
    s.onload = resolve;
    s.onerror = () => { loading.delete(url); s.remove(); reject(new ScriptError(url)); };
    document.head.appendChild(s);
  });
  loading.set(url, p);
  return p;
}

export function loadCss({ url, sri }) {
  if (document.querySelector(`link[href="${url}"]`)) return;
  const link = document.createElement('link');
  link.rel = 'stylesheet';
  link.href = url;
  link.integrity = sri;
  link.crossOrigin = 'anonymous';
  document.head.appendChild(link);
}

// YAML con js-yaml, in alternativa JSON
export async function parseSpec(text) {
  try {
    if (!window.jsyaml) await loadScript(CDN.jsYaml);
    return window.jsyaml.load(text);
  } catch {
    return JSON.parse(text);
  }
}

// specifica OpenAPI 3 o Swagger 2: la chiave in cima al file, nei primi 4 KB
const SPEC_FILE = /\.(ya?ml|json)$/i;
const SPEC_HEAD = /^\s*["']?(openapi|swagger)["']?\s*:\s*["']?\d/m;
export const isSpec = (file, text) => SPEC_FILE.test(file || '') && SPEC_HEAD.test(String(text || '').slice(0, 4096));

export default {
  activate(ctx, editor) {
    editor.addPreview?.({
      id: 'openapi',
      label: () => ctx.t('preview.label'),
      icon: 'file-code',
      matches: ({ path, text }) => isSpec(path, text),
      mount(el, info) {
        el.classList.add('swagger-preview');
        el.innerHTML = `<div class="swagger-preview-msg">${ctx.ui.esc(ctx.t('preview.loading'))}</div>`;
        let ui = null, gone = false, pending = info.text, last = null;
        const fail = e => {
          if (gone) return;
          const detail = e instanceof ScriptError ? ctx.t('error.script', { url: e.url }) : e.message;
          el.innerHTML = `<div class="swagger-error">${ctx.ui.esc(ctx.t('error.load', { error: detail }))}</div>`;
        };
        (async () => {
          loadCss(CDN.swaggerCss);
          await loadScript(CDN.swaggerBundle);
          const spec = await parseSpec(pending);
          if (gone) return;
          el.innerHTML = '';
          const host = document.createElement('div');
          el.appendChild(host);
          last = pending;
          ui = window.SwaggerUIBundle({
            spec, domNode: host,
            presets: [window.SwaggerUIBundle.presets.apis],
            layout: 'BaseLayout',
            deepLinking: false, // niente modifiche all'hash della pagina (è di Kelbo)
            defaultModelsExpandDepth: 1, defaultModelExpandDepth: 1,
            validatorUrl: null,
          });
          if (pending !== last) { last = pending; ui.specActions.updateSpec(pending); }
        })().catch(fail);
        return {
          // Swagger UI legge YAML e JSON e mostra lui gli errori della specifica
          update(text) { pending = text; if (ui && text !== last) { last = text; ui.specActions.updateSpec(text); } },
          destroy() { gone = true; el.innerHTML = ''; el.classList.remove('swagger-preview'); },
        };
      },
    });
  },
};
