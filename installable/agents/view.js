// Pagina degli agenti (di norma un pulsante nell'header): la configurazione, per tutte le sezioni
// che li usano, e le sessioni aperte, da mostrare nel pannello laterale o chiudere
import { configure, showSession } from './addon.js';

export default {
  async mount(ctx) {
    const t = ctx.t, ui = ctx.ui, { esc } = ui;
    const tapi = ctx.apiFor('terminal');
    ctx.root.innerHTML = `<div class="agents-page">
        <section class="agents-page-box"><div data-config></div></section>
        <section class="agents-page-box"><h3>${esc(t('openSessions'))}</h3><div data-sessions></div></section>
      </div>`;
    const cfg = ctx.root.querySelector('[data-config]');
    const list = ctx.root.querySelector('[data-sessions]');
    // la configurazione disegnata nella pagina, non in un dialog; Annulla e Salva la ridisegnano
    const mount = {
      show: (title, body, footer) => {
        cfg.innerHTML = `<h3>${esc(title)}</h3>${body}<div class="agents-page-foot">${footer}</div>`;
        return cfg;
      },
      close: () => draw(),
    };
    const draw = () => configure(ui, ctx.api, () => {}, mount);
    async function sessions() {
      let all = [];
      try { all = ((await tapi.get('/sessions')).sessions || []).filter(s => s.tag?.startsWith('agents:')); } catch { /* terminale non attivo */ }
      list.innerHTML = all.length
        ? `<ul class="agents-sessions">${all.map(s => `<li data-id="${esc(s.id)}"><span class="agents-session-title">${esc(s.title)}</span>
            <span class="agents-session-state">${esc(s.exited ? t('ended') : t('running'))}</span>
            <button type="button" class="btn btn-ghost btn-sm" data-show>${ui.icon('panel-right')} ${esc(t('show'))}</button>
            <button type="button" class="btn btn-ghost btn-sm" data-close title="${esc(t('closeSession'))}" aria-label="${esc(t('closeSession'))}">${ui.icon('trash-2')}</button></li>`).join('')}</ul>`
        : `<p class="agents-help">${esc(t('noSessions'))}</p>`;
      list.onclick = async e => {
        const li = e.target.closest('li[data-id]');
        const info = li && all.find(s => s.id === li.dataset.id);
        if (!info) return;
        if (e.target.closest('[data-show]')) showSession(ctx, info);
        if (e.target.closest('[data-close]')) {
          try { await tapi.post(`/sessions/${encodeURIComponent(info.id)}/close`, {}); } catch (err) { ui.toast(err.message, 'error'); }
          sessions();
        }
      };
    }
    this.refresh = () => { draw(); sessions(); };
    this.refresh();
  },
  // a ogni apertura della pagina: agenti e sessioni di adesso
  show() { this.refresh?.(); },
};
