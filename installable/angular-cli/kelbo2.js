// Questa versione è per Kelbo 3 (backend in Rust, bin/kelbo-angular-cli): Kelbo 2 non la carica mai
// ("kelbo": ">=3") e installa l'ultima versione JavaScript; il file c'è perché Kelbo 2 vuole un
// "backend.module" valido anche nei manifest che poi scarta.
module.exports = () => { throw new Error('angular-cli richiede Kelbo 3'); };
