---
date: 2026-12-12
topic: one-server-one-backend
---

# One server, one backend; the controller owns the execution environment

## Summary

Every Narsor server has exactly one backend, served by one controller that
the server either starts itself or that registers from outside. The server
assembles and seals only the task definition; the controller assembles the
execution environment of its own kind from its own configuration. Backend
ids, backend selection, the catalogue backend file and the workstation
trust scope are removed.

---

## Problem Frame

Narsor was built for a server with several backends, each served by its own
controller and chosen per task by id. No supported setup uses more than
one: a local install uses the built-in `local` backend, the network server
on a VM uses one `workstation` backend, and a Kubernetes instance uses one
`k8s` backend. The multi-backend model still shapes the product: the
catalogue backend file, `--backend`, `narsor-cli backend default`, a
per-backend queue, backend columns in the TUI and the web, a chart value
for the backend id, and a trust scope with its own enrollment consent.

The server also carries knowledge that belongs to the controller. At task
creation it assembles the whole launch spec, and the spec differs by the
kind of runner: a Kubernetes task needs an image pinned by digest, a
runtime bundle and registered secrets; a local task needs the sealed task
image definition with its component scripts, and may use a local folder as
its workspace, which the server reads from its own disk. The server must
therefore know what kind of runners its backend starts and how each kind
prepares them.

The catalogue backend file carries little that is used: kind, trust scope,
capabilities and description serve only the multi-backend model; task
resources are used only by the Kubernetes controller; the slot and
usage-wait periods are scheduler settings; the harness allowlist restates
what the task image contains; and secret keys duplicate declarations that
already exist in `runtime.yaml` and profiles.

---

## Setups after the change

| Setup | Who starts the controller | Controller kind | Tasks run |
|---|---|---|---|
| Local (laptop or VM), trusted server | the server | local | on the same machine: process or Docker |
| Network server on a VM | the server | local | on the same VM: Docker by default, process only with explicit consent |
| Network server, external local controller | an operator (another VM, a container) | local | on the controller's machine, under the controller's own untrusted-server checks |
| Kubernetes instance | the chart (Deployment in the namespace) | kubernetes | Pods in the namespace |

---

## Requirements

**One controller per server**
- R1. A server has exactly one backend, served by one controller at a time. A server setting says only who starts the controller: the server itself (`local`) or someone else who registers it with an enrollment code (`external`). No setting or file names a backend id, and the server has no setting for the runner kind.
- R2. Task creation, the CLI, the TUI, the web interface and the owner API no longer accept, show or ask for a backend. `--backend`, `narsor-cli backend default` and the default-backend setting are removed.
- R3. The queue, task positions and slots are per server. The task budget stays `server.max_concurrent_tasks`.
- R4. Controller enrollment and the controller lease stay, per server: one controller identity holds the lease, and a new controller fences an old one.
- R5. With `external`, until a controller has enrolled, tasks can be created and wait in the queue with the reason that no controller is connected. (Today's "controller offline" reason.)

**The local controller in network mode**
- R6. A network server set to `local` starts and supervises its own local controller, as a trusted server does today. Tasks run only on the server's machine.
- R7. The Docker work mode is allowed in network mode and is the default work mode of a network server that starts its own local controller, including in the installer's `server` role.
- R8. The process work mode of a controller the network server starts needs an explicit consent setting in the configuration file (with its environment variable, like every setting). Without it the server refuses to start and names the setting. The installer writes the consent only on an explicit installer option, with a comment that states the risk: a task runs as the server's account and can read the server's state, other tasks and the automation secrets.
- R9. A local controller that registers from outside (`external`) stays possible, on another machine or in a container. It keeps its existing checks against an untrusted server. The `workstation` trust scope and the `--accept-workstation-risk` consent of enrollment are removed; whether the Docker work mode stays refused for an external local controller is decided in planning.

**Split of the launch spec**
- R10. The server assembles and seals the task definition: the pinned workflow and its version, the inputs, the chosen repositories, branches and commits, the title and the ticket. Gates, automation queues, the conductor and the history keep reading it on the server.
- R11. The controller assembles the execution environment of its own kind, from its own configuration: the task image (or its definition and component scripts for a Docker build), the runtime bundle, tools, the profile, secrets and their delivery, task resources, and a local folder used as a workspace. This holds for every controller kind; the server does not read `runtime.yaml`, profiles or local workspace folders.
- R12. The runner can verify both parts: the task definition sealed by the server and the environment assembled by its controller. Neither the runner nor the task's code can change either part (the launch-definition invariant, D96, keeps holding for the task definition).
- R13. An environment that cannot be assembled (no image, an unknown profile, a missing secret) stops the task at its start with a readable problem that names what is missing; the task does not start and can be started again after the fix.
- R14. Refreshing a stopped task's environment, the environment drift shown by `task show`, and the environment identity are produced by the controller and reported to the server; the server only shows them.

**Configuration that leaves the catalogue backend file**
- R15. The catalogue has no backend file. Kind, trust scope, capabilities and description are removed.
- R16. Task resources (default and maximum) are settings of the Kubernetes controller. The local backend does not limit task resources, as today.
- R17. The slot-release periods and the usage-limit wait periods become settings of the server configuration, with today's defaults.
- R18. The harness allowlist is removed. Whether a harness runs is decided by the task's image or host; a missing harness is reported as today.
- R19. A secret is declared in one place (`runtime.yaml` or a profile), with its name and delivery. On Kubernetes its value is read from one Secret of the namespace whose key is the secret's name. On the local backend its value comes from the token store, as today.

**Compatibility**
- R20. Old backend files in a catalogue, and removed configuration keys, are ignored with one warning that names where each setting now lives. Their values are not carried over.
- R21. Stored task records, launch specs and events that carry a backend id or a server-assembled environment are read and keep working; the backend id is ignored and new data does not contain it. No data migration.
- R22. `updates.md` describes the update: which settings move where, the update order, and how a Kubernetes user moves existing task secrets into the one Secret.

**Tests and documentation**
- R23. The `fake` backend kind stays only if tests cannot do without it, and then only as a test double, not as a kind a catalogue or configuration can name.
- R24. The installation, operations, user and developer documentation describe the setups above and the new split of responsibility; the architecture decisions that change (D82, D83, D96 and others found in planning) are amended.

---

## Acceptance Examples

- AE1. **Covers R6, R7.** Given a network server on a VM installed with the `server` role and default options, when the owner creates a task from their laptop, the task runs in a Docker container on the VM, started by the controller that the server started.
- AE2. **Covers R8.** Given a network server configured for the process work mode without the consent setting, when it starts, it refuses to start and names the consent setting. With the consent setting, it starts and logs a warning.
- AE3. **Covers R5.** Given a server set to `external` with no enrolled controller, when the owner creates a task, the task is queued and shows that no controller is connected; when a controller enrolls, the task starts.
- AE4. **Covers R11, R13.** Given a Kubernetes instance whose `runtime.yaml` names a task image that does not exist in the registry, when a task starts, it stops with a problem that names the image; after the user fixes `runtime.yaml` and starts it again, it runs.
- AE5. **Covers R19, R22.** Given a Kubernetes task whose profile declares the secret `github-token`, when the namespace's task Secret has the key `github-token`, the task gets the value with the declared delivery; when the key is missing, the task stops at its start with a problem that names the secret and the Secret.
- AE6. **Covers R20.** Given a Kubernetes instance whose catalogue ConfigMap still holds the backend key from an older chart, when the upgraded server starts, it starts, ignores the key, and logs once where resources, periods and secrets are configured now.
- AE7. **Covers R21.** Given tasks created before the update, when the upgraded server lists, resumes and archives them, they work as before.

---

## Success Criteria

- An operator chooses a setup from the table and never meets a backend id, a backend file or a backend choice.
- The server contains no logic that depends on the kind of runner; adding a new controller kind needs no server change.
- A network server on a VM runs tasks isolated in Docker without extra configuration; running them as host processes is a visible, explicit decision.
- Existing local, VM and Kubernetes installations keep their tasks and start after the update; the only manual step is moving Kubernetes task secrets, described in `updates.md`.
- A planner can derive the work from this document without deciding product behavior.

---

## Scope Boundaries

- Several backends in one server, now or as a later option.
- Moving the task definition (workflow, inputs, repositories) to the controller: gates, queues and the conductor need it on the server.
- Limiting CPU and memory of local tasks.
- Stronger isolation of the Docker work mode (host network, the `docker` group).
- High availability or several owners per server.

---

## Key Decisions

- One backend per server: no supported setup uses more, and the model costs complexity in every layer.
- The setting says who starts the controller (`local` / `external`), not where tasks run or what kind the backend is: the kind belongs to the controller.
- The controller assembles the execution environment: separation of responsibility — the server does not need to know how a controller kind prepares its runners or what it needs. The server keeps the task definition because gates, queues, the conductor and the history read it.
- An external local controller stays allowed (another VM, a container); its untrusted-server checks stay, the workstation trust scope and its consent go.
- Docker by default when a network server starts its own local controller; process only with consent in the configuration file, because a remotely reachable server should not run tasks with its own rights unless the operator decides so where `config show` reports it.
- No catalogue backend file: each live field has a better owner (Kubernetes controller, server configuration, secret declaration) or no purpose.
- One Kubernetes Secret keyed by secret name: the user declares a secret once and stores its value the same way on every backend.
- Old backend files and removed keys are ignored with a warning rather than refused: refusing would stop every Kubernetes instance after the update.
- Stored backend ids and server-assembled environments of old tasks keep working without migration.

---

## Dependencies / Assumptions

- All Narsor binaries are upgraded together, as for earlier protocol changes.
- A local controller started by the server sees a loopback control plane, so its untrusted-server checks and the Docker refusal do not apply to it.
- Kubernetes task Pods can mount one namespace Secret with only the keys a task declares.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R10–R12][Technical] How the two sealed parts reach the runner and how the runner verifies them; what stays of the server-side digest and of the controller's spec fetch (D82).
- [Affects R11][Technical] Where each controller kind reads `runtime.yaml` and profiles (a controller setting, the shared catalogue directory, a ConfigMap) and how a local folder workspace is chosen and checked on the controller.
- [Affects R14][Technical] How `refresh-env` and drift reach the controller and come back, for a stopped task.
- [Affects R21][Technical] How stored specs with a server-assembled environment and hashed secret references (`SecretReference` with a backend id) keep verifying.
- [Affects R9][User decision during planning] Whether an external local controller may use the Docker work mode.
- [Affects R16][Technical] How `narsor-admin doctor` reads the largest task for `quota-fits-task` once resources live in the controller settings.
- [Affects R19][Technical] The name of the task Secret, and whether the chart seeds it empty.
- [Affects R4][Technical] How the controller lease and enrollment are keyed without a backend id.
- [Affects R23][Needs research] Whether the backend contract tests can run without the `fake` kind.
