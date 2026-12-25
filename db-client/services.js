// Servizi di db-client fatti di funzioni, per i motori JavaScript (ctx.require('db-client')):
// node-host li carica da qui (backend.jsServices) perché non possono passare dal core in Rust.
// sqlText(opzioni): istruzioni, segnaposto e conteggio con le regole di un dialetto;
// schemaDiff(opzioni): confronto tra schemi, avvisi e nome della migration.
module.exports = { sqlText: require('./sqltext'), schemaDiff: require('./schemadiff') };
