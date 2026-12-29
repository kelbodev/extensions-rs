# Changelog

All notable changes to the `kubectl` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `kubectl@<version>`.

## [Unreleased]

## [3.1.1] - 2026-12-29

### Fixed

- The lines of the streams (SSE) reach Kelbo without waiting for its answer, with Kelbo 3.0.0-beta.3 or later: the handler that writes them is no longer held by every line (with the terminal, the input and the opening of the streams could wait seconds while an agent redraws the screen). With older versions of Kelbo as before.

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.0] - 2026-12-26

### Changed
- The section is native (`ui.json`, drawn by Kelbo 3's native shell): the web page (`view.html`, `sidebar.html`, `view.js`, `style.css`) is gone. Pods are reloaded every five seconds instead of the live watch (`GET …/pods/watch` stays for other clients); logs open in a window with the last lines, reloaded, instead of the output drawer; the chosen namespace is not remembered between sessions. Port-forward opens the Tunnel section's server dialog filled in, as before. Needs a Kelbo 3 with the native shell's `section` action carrying `set` and `open`, and `$if` texts.

### Added
- `GET /native/view?context=&namespace=&tab=`: the namespace to show (the one asked if it exists, else `default` or the first), the namespaces, whether the context is protected and the pods or workloads with what the section shows (status tone, age, labels, the tunnel to create for a port-forward); a kubectl error is in the answer (`error`).
- `GET /contexts/:context/namespaces/:namespace/pods/:name/log-text?container=&tail=&previous=`: the last lines of a pod's logs as text, with its containers.
- The answers of delete, rollout restart, scale and protection say what the interface shows next, in `ui`.
- Requires `kelbo3 >=3.0.0-alpha.8`.

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs` and `src/kube.rs`, executable `kelbo-kubectl`, downloaded by Kelbo 3 from the release of the tag): same routes, answers, errors, SSE streams (pod watch, logs), `kubectl` section (validation, merge on import), MCP tools and "Kubernetes port-forward" tunnel transport (fields, validation, following the deployment of a replaced pod) as 1.0.0, compared request by request against the fake kubectl of the tests. Needs Kelbo 3.0.0-alpha.5, which gives the transport's `502` and `503` errors to the Tunnels section with this extension's messages. Kelbo 2 keeps installing 1.0.0.

## [1.0.0] - 2026-11-13

### Added
- **Kubernetes section** (Kelbo 2.34) with the `kubectl` of the machine (or `KELBO_KUBECTL`), run without a shell, always with `--context` and `-n` explicit; contexts from the user's kubeconfig (never copied), the current one marked; namespaces per context, the last one used remembered per context in this browser.
- **Pods**: status as `kubectl get pods` shows it (Running, CrashLoopBackOff, Completed, Terminating…), ready containers, restarts, age, node, owner deployment; filter by name, status, node or `label=value`; **live** updates from `kubectl get pods -w -o json --output-watch-events` (added, changed and removed pods, the changed rows highlighted).
- **On a pod**: describe (events included), **logs** in the bottom panel (container, last lines, follow, previous run), delete. **Workloads**: deployments and stateful sets with ready replicas, rollout restart and scale.
- **Confirmation for every change**; a context marked **protected** (🔒 in the sidebar, e.g. production; saved in `config.json`, *Export* checkbox) asks to type its name, checked by the server too.
- **Kubernetes port-forward** as a tunnel transport of the Tunnels section (`tunnel-transport`): context → namespace → service, deployment, stateful set or pod → port, chosen from the live lists; ready when kubectl prints *Forwarding from*; a pod replaced by its deployment is followed by forwarding to the deployment. *Port-forward…* on a pod opens the Tunnels form already filled in, with the pod's deployment when it has one.
- **MCP tools** (read-only): `kubectl_contexts`, `kubectl_namespaces`, `kubectl_pods` (without labels, environment or secrets), `kubectl_logs` (at most 1000 lines).
