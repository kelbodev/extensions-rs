// Pulsante degli agenti (di norma nell'header): apre la configurazione nel dialog di Kelbo, per
// tutte le sezioni che usano gli agenti (frontend.panel false: nessuna pagina propria)
import { configure } from './addon.js';

export default {
  launch(ctx) { configure(ctx.ui, ctx.api); },
};
