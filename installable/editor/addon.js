// Add-on del modulo HTTP (punti request-sent e response-actions): l'ultima richiesta inviata dalla
// sezione HTTP si ricorda, così l'editor la rilancia dalla sua barra di stato; sulla risposta
// "Apri nel codice" porta al file e alla riga della rotta che gestisce la richiesta.
const STORE = 'kelbo.editor.httpLast';
const MAX_BODY = 100000;

export default {
  activate(ctx, http) {
    http.onRequestSent?.(info => {
      if (!info?.section?.id || !info.request) return;
      if (String(info.request.body || '').length > MAX_BODY) return;
      const call = { section: info.section.id, sectionLabel: info.section.label, project: info.section.projectId || null, request: info.request, from: 'http', at: Date.now() };
      try { localStorage.setItem(STORE, JSON.stringify(call)); } catch { /* solo per questa pagina */ }
      ctx.bus.emit('editor:http-last', call);
    });
    http.addResponseAction({
      icon: 'file-code',
      label: ctx.t('http.openCode'),
      title: ctx.t('http.openCodeTitle'),
      when: target => !!target.section?.projectId && !!target.url,
      run: target => ctx.open('editor', { route: { method: target.request?.method || 'GET', url: target.url, project: target.section.projectId } }),
    });
  },
};
