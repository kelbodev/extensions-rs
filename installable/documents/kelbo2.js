// Questa estensione è solo per Kelbo 3 (backend in Rust, bin/kelbo-documents): Kelbo 2 non la carica mai
// ("kelbo": ">=3"); il file c'è perché Kelbo 2 vuole un "backend.module" valido anche nei manifest che poi scarta.
module.exports = () => { throw new Error('documents richiede Kelbo 3'); };
