---
date: 2026-12-23
topic: approve-catalogue-from-laptop
---

# Approve the catalogue from the user's computer

## Summary

The owner changes the catalogue of an instance with one action: **approve**.
A client on their computer collects their catalogue folder and the team's
catalog sets, shows what differs from the running version, builds the images
when necessary, and sends the complete result to the server. It works the
same for a local server, a VM and Kubernetes.

---

## Problem Frame

The catalogue of one instance is in several places today, and each place has
its own way to change it (`docs/user/catalogue.md`, `docs/user/task-image.md`,
`docs/user/kubernetes.md`). On a Kubernetes instance with a laptop as the
frontend:

| Part | Where it is | How the owner changes it |
| --- | --- | --- |
| Runtime definitions and components | The laptop | Edit files, then `narsor-cli image build` |
| Workflows, automations, queues, set registrations | The ConfigMap `narsor-catalog` | `kubectl`, renamed keys, a server restart |
| Profiles | The same ConfigMap | `kubectl`, no restart |
| Copies of the catalog sets | The server's volume | The server updates them by itself |
| Repositories | The server's volume | `narsor-cli repo add` or the web |

This causes these problems:

- **Set components cannot be built.** Only a server fetches a set, and the
  build reads its components from the laptop. On a computer without a local
  server, a build that names `team/glab` fails.
- **Set scripts change without the owner.** The server activates a new set
  version within a day. Its automation scripts run with the owner's secrets.
- **Scripts and tools do not change together.** A new automation can need a
  tool that the published image does not have. It fails when it runs.
- **The server holds access that it need not have.** The secret that fetches
  a set is in the cluster, and every automation script can read it there.
- **A second computer has no runtime definitions**, and a lost computer means
  lost definitions.

The problem comes from the analysis of the current design. No observed user
report is behind it.

---

## The model

```mermaid
flowchart LR
    folder["your catalogue folder"]
    git["git repositories<br/>of catalog sets"]
    subgraph laptop["your computer"]
        client["client: compare, show,<br/>approve, build"]
    end
    reg["image registry"]
    server["server:<br/>approved catalogue<br/>+ image references"]
    run["tasks and automations"]
    folder --> client
    git -- "your own git access" --> client
    client -- "push (not for a build<br/>that stays in local Docker)" --> reg
    client -- "complete approved version" --> server
    server -- "running version, to compare<br/>or to restore the folder" --> client
    server --> run
    reg --> run
```

| Place | Its role |
| --- | --- |
| The user's computer | The source: collects, compares, asks for approval, builds images, sends |
| The server | Stores the approved version and uses it. Never fetches a set, never changes the catalogue by itself |
| The controller | Runs the images with the approved profiles, which it gets from the server. Never builds an image |

---

## Actors

- A1. Instance owner: edits the folder, reads the changes and approves them.
- A2. Client on the owner's computer (`narsor-cli`, the TUI, a local
  `narsor-web`): collects, compares, builds and sends.
- A3. Server of the instance: stores and uses the approved version.
- A4. Controller of the instance: runs tasks and automations on the images of
  the approved version.
- A5. Set author: maintains a catalog set in a git repository.

---

## Key Flows

- F1. The owner changes their own catalogue
  - **Trigger:** A1 changes files in the folder.
  - **Actors:** A1, A2, A3, A4
  - **Steps:** A2 compares the folder with the running version and shows the
    differences. A1 approves. A2 builds and pushes an image if one is
    necessary, then sends the complete version. A3 activates all of it at
    once.
  - **Outcome:** New tasks and automation runs use the new version.
  - **Failure path:** If the build, the push or the sending fails, the previous
    version stays active, and A1 can try again.
  - **Covered by:** R1, R2, R5, R6, R9, R10, R11, R21, R23, R28

- F2. A catalog set has a new version
  - **Trigger:** A1 starts the TUI or a local `narsor-web` and the last check
    is older than the check interval, or A1 asks for a check.
  - **Actors:** A1, A2, A3, A5
  - **Steps:** A2 fetches the set in the background with A1's git access. If
    it differs from the approved version, A2 shows a proposal: show the
    changes, approve, or later. The rest is as in F1.
  - **Outcome:** The new set version is active only after the approval.
  - **Failure path:** If the set cannot be fetched, A2 shows the reason. The
    approved version stays active, and the folder can still be approved.
  - **Covered by:** R3, R4, R7, R9, R12, R25

- F3. A new instance
  - **Trigger:** A1 connects to an instance that has no approved catalogue.
  - **Actors:** A1, A2, A3
  - **Steps:** A2 says that the instance has no catalogue. If A1 has no
    folder, A2 offers to create one with an example. A1 approves it as in F1.
  - **Outcome:** The first approval makes the instance usable.
  - **Covered by:** R16, R24

- F4. Another computer
  - **Trigger:** A1 uses a computer without the folder.
  - **Actors:** A1, A2, A3
  - **Steps:** A2 downloads the approved catalogue from A3 into a new folder.
  - **Outcome:** A1 continues from the running version.
  - **Covered by:** R13, R14, R15, R24, R26

---

## Requirements

**One source and one action**
- R1. The owner keeps the whole own catalogue in one folder on their computer:
  workflows, automations, queues, profiles, repositories, set registrations,
  the two runtime definitions and own components. Git is not necessary for it.
- R2. The approval is the only way to change the catalogue of an instance. It
  is the same action in every mode: a local server, a VM and Kubernetes. A
  saved file has no effect before the approval.
- R3. The client fetches the registered catalog sets with the owner's own git
  access. The server does not fetch sets and has no secret and no network
  access for that purpose.
- R25. The current restrictions on the content of catalog sets stay: only
  listed files, no paths outside the repository, no symbolic links, the size
  limits, the `credentials` list and the
  permitted remotes. The client applies them when it fetches a set. Before the
  activation, the server checks again those that it can verify.
- R4. The TUI and a local `narsor-web` check in the background, at most once
  per check interval. A manual check is always available. There is no update
  while no client runs.
- R24. A folder belongs to one instance. The approval shows the instance and
  the folder. If the client does not know the version that a folder is based
  on, it shows all differences and says so before the approval.
- R27. Every controller uses the profiles of the approved version, which it
  gets from the server: the server's own local controller and the Kubernetes
  controller. No controller reads profiles from a catalogue directory or a
  ConfigMap. Secret values still come from the controller's own store.
- R29. A task from a server on another computer never runs as a process of the
  user on this computer. `narsor-controller local` refuses to start with such
  a server and gives the reason. `narsor-controller kubernetes` can still use
  a server at any address, because its tasks run in Pods.

**Reading and approving**
- R5. Before the approval, the client shows every difference from the running
  version, by source: added, changed and removed items, script texts, changed
  tools, component files and `start` scripts (R30), and whether an image must
  be built. It shows
  each item or component that gets a secret it did not have before, also when
  the instance already holds that secret, and each changed delivery (variable
  or file) of a secret. When a new set version adds a component that the
  owner's runtime definitions do not name, the client names the component.
- R6. The owner approves a source as a whole. The own folder and each set are
  separate sources, all selected by default. The owner can leave out a source;
  its approved version then stays in use. Single files cannot be selected.
  The registration of a set belongs to the source of that set. An image is
  built from exactly the combination that will be activated. The client checks
  this combination before the build. It refuses the approval when a file is
  not valid, when an item names an item that is not in the combination, or
  when the content of a set does not come from its registered repository. It
  names the file or item, the problem and the source.
- R7. No script of a new set version runs on the owner's computer before the
  owner has approved that script. A check that cannot read a tool's version
  for this reason says so.
- R8. Each runtime image comes from the owner's own definition. The base of
  the image is the owner's choice, as today. It can be a ready image of a
  team, which needs no build when no component has an install script.
- R22. New upstream versions of tools and a new base digest, without a change
  in the folder or a set, are a separate item for each runtime. The owner can
  leave the item out, or skip exactly these versions, as today. An approval
  without the item keeps the approved image when no image definition changed.
- R23. The clients show that the folder has changes without an approval: when
  a client starts and when the owner creates a task. This does not wait for
  the check interval of the sets.
- R28. One `narsor-cli` command shows the differences of the own folder and
  approves them after one confirmation, without a check of the sets.

**Activation**
- R9. The server activates the catalogue and its images together. New scripts
  never become active before the image that was approved with them.
- R10. If a step before the activation fails, the previous version stays
  active as a whole.
- R21. The server keeps at least the previous approved version with its image
  references. The owner can activate it again from a client with one action
  and without a build. This makes a new approved version, so R14 applies to
  other computers. The folder does not change, and the client shows how it
  differs from the active version.
- R11. The client builds only what changed. Tasks that exist keep their pinned
  definition and environment. The automation worker is replaced only when the
  automation runtime changes. The component files and `start` scripts are the
  exception (R30): an existing task gets the current ones at its next start.
- R12. When a secret that the approved version names has no value on the
  instance, the client and the existing problem views name the secret and say
  where to store it. Secret values are never part of the catalogue that is
  sent.

**Component files**
- R30. A component can have a folder of files, for example an `AGENTS.md`, and
  a `start` script. They replace `home`: no controller copies files of its own
  computer. They work in the same way in local Docker, on a VM and on
  Kubernetes, also for components of a set. The script runs in the container
  at every start of a task's runner and of the automation worker, and decides
  whether to copy, replace or skip a file. The files stay on the instance until
  the approved component no longer defines them; the end of a task does not
  remove them. A change needs an approval but no image build. A credential
  stays a `file` secret. The script can read every secret of its container, and
  the approval says so.

**More than one computer**
- R13. The server keeps the complete approved catalogue, including the runtime
  definitions, the components and the exact commit of each set. The owner can
  download it to another computer.
- R14. If another computer approved a version after the one that this client
  compared with, the client refuses to overwrite it and shows the newer
  version. The client records the approved version that the folder is based
  on. After a refusal, it takes into the folder the items that only the other
  computer changed and keeps the items that only this folder changed. It lists
  each item that both changed. The owner resolves these items in the folder
  before a new approval.
- R15. Each downloaded script that differs from the baseline on this computer
  needs the owner's consent before its first use, after the client shows it.
  This applies to the first download and to every later one. The consent and
  the baseline for it are stored on that computer, not taken from the server.
- R26. The client sends only catalogue files that are inside the folder, and
  does not follow symbolic links out of it. A download writes only inside the
  target folder. A path that breaks this rule is refused with the reason.

**Installation and update**
- R16. The ConfigMap `narsor-catalog` is removed. A new instance has no
  catalogue until the first approval, and the clients say so and name the next
  step.
- R17. Dropped on 2026-12-23: there is no backward compatibility. Every
  installation starts on a clean system, and nothing is imported.
- R18. Commands and views that write catalogue items directly on the server
  today (add and remove a repository) change the folder instead, and the
  change needs an approval. A client without the folder does not offer them.

**Image work belongs to the client**
- R19. The client checks, builds and pushes images. `narsor-controller` is not
  necessary for it, and the `frontend` role does not install it. All clients
  use one implementation.
- R20. The local controller still removes old local images, and never removes
  an image that is in use, waits for an approval or belongs to a kept version
  (R21).

---

## Acceptance Examples

- AE1. **Covers R3, R9.** Given a Kubernetes instance and a laptop without a
  local server, when the folder names the component `team/glab` and the owner
  approves, the image is built with that component, and the cluster holds no
  secret for the set repository.
- AE2. **Covers R2, R5.** Given a local server, when the owner saves a changed
  workflow, a new task still uses the approved workflow, and the client shows
  the difference. After the approval a new task uses the changed one.
- AE3. **Covers R6.** Given an unfinished workflow in the folder and a fix in
  the set `team`, when the owner approves only `team`, the fix is active and
  the unfinished workflow is not.
- AE4. **Covers R9, R10.** Given a new set version with an automation and a new
  tool, when the image build fails, neither the automation nor the tool is
  active, and the previous automations run as before.
- AE6. **Covers R7.** Given a set with a changed `version` script, when the TUI
  starts and checks, the script does not run. The proposal shows its new text.
- AE7. **Covers R14.** Given two laptops that compared with version 5, when the
  first one approves version 6, an approval from the second one is refused and
  shows version 6. The second folder then gets the items that only version 6
  changed, and its own changes stay.
- AE8. **Covers R15.** Given a new laptop, when the owner downloads the
  catalogue and starts a check, no downloaded script runs before the owner has
  seen it and agreed.
- AE9. **Covers R12.** Given a new component that names `gitlab-token`, when
  the instance has no value for it, the owner sees the name and where to store
  it.
- AE10. Dropped with R17.
- AE13. **Covers R30.** Given a component with an `AGENTS.md` and a `start`
  script, when the owner approves a changed `AGENTS.md`, no image is built, and
  an existing task has the new text after its next start.
- AE11. **Covers R16.** Given a new instance, when the owner connects without a
  folder, the client offers an example folder and names the approval as the
  next step.
- AE12. **Covers R4, R2.** Given a new set version while no client runs, the
  instance continues on the approved version without a time limit.

---

## Success Criteria

- An owner of a Kubernetes instance changes any part of the catalogue without
  `kubectl`, without a restart and without knowing which component reads it.
- An owner learns one procedure, and it does not change when they move from a
  local server to Kubernetes.
- A set component can be built on every computer that can fetch the set.
- No set content becomes active on an instance without the owner's approval.
- A planner can write the plan without deciding product behavior.

---

## Scope Boundaries

- No automatic activation of set updates, not even for a trusted set.
- No selection of single files in an approval.
- No editor for the catalogue in Narsor, and no git commands (commit, push,
  merge) for the owner's folder.
- No declaration of the tools that a script needs, and no check that an image
  has them. A missing tool shows as a script error, as today. The owner of an
  own image is responsible for its tools.
- No new way to store secret values on Kubernetes. They stay in the two
  Secrets that the owner edits with `kubectl`.
- No image build in the cluster.
- No ready images in a catalog set. To use a team image, the owner names it as
  `base` in their own runtime definition. When `base` is a tag, a new digest
  is a proposal (R22), separate from a new version of the set.
- No change to `backend.yaml` and the ConfigMap `narsor-controller-config`,
  except the removal of `catalog_dir`.
- No prepared catalogue from the administrator for a new instance.

---

## Key Decisions

- **The user's computer is the source.** The server gets only the result. With
  a mandatory approval, a server-side fetch could only announce a new version,
  and it would need a secret that the owner's computer does not need. The cost
  is that a set fix, also an urgent one, reaches an instance only when its
  owner runs a client and approves.
- **Not only a pinned `ref`.** A registration that pins a set to a commit
  already stops updates without the owner. It does not show the differences,
  does not make set components available for a build on the laptop, does not
  activate scripts and images together, and keeps the fetch secret on the
  server.
- **Every controller gets the profiles from the server.** One path keeps R2
  true in every mode.
- **No local controller for a server on another computer.** It runs tasks
  without a container, so whoever controls the server can run any program on
  that computer (`docs/operations/server.md`). The setup is only a side effect
  of the free choice of the server address, which Kubernetes needs. The
  controller makes the check, because the server is the side that is not
  trusted. A tunnel to a loopback address can go around the check. This is
  accepted, because the owner must set it up on purpose.
- **The folder, not a git repository, holds the own catalogue.** A repository
  only for one person is an unnecessary complication. Git is for sharing in a
  team.
- **One model in all modes.** The cost is one more step for a local user: a
  saved file is no longer active at once.
- **One delivery, not stages.** The change is delivered as a whole, although
  some problems could be solved separately. Stages would need a time in which
  the client and the server both fetch the sets.
- **Catalogue and images are activated together.** This solves the missing tool
  of a new automation when the scripts and the tools come from one version.
- **No ConfigMap, not even as a starting catalogue.** A second way to the
  server brings back two models. The cost is that the administrator cannot
  prepare an instance.
- **The client owns image work.** The running controller builds nothing today.
  The one-shot command is in its program only to have one implementation, and
  the shared library `narsor-docker` already has the main logic. An image is
  now built from a combination of sources that only the client knows (R6). A
  separate program would need a new contract for this combination, the
  consents and the result.

These decisions replace earlier ones:

| Earlier decision | Where | Now |
| --- | --- | --- |
| R17: the image definition lives only on the user's computer; the rest stays in the ConfigMap | `docs/brainstorms/2026-12-19-task-image-update-check-requirements.md` | R1, R13, R16 |
| R2, R3: a one-shot `narsor-controller` checks and builds; the `frontend` role installs it | the same document, and D102 in `docs/dev/architecture.md` | R19 |
| R8: registrations are a key of the ConfigMap | `docs/brainstorms/2026-12-19-shared-catalog-sets-requirements.md` | R1, R16 |
| R9, R14: the server updates each set once a day with a secret of the instance | the same document | R3, R4 |
| Success criterion: every instance that tracks a branch has a change within a day | the same document | R2, R4 |
| "No approval step on the instance for new or changed set items" | the same document, Scope Boundaries | R5, R6 |
| R13: each runtime is published separately | `docs/brainstorms/2026-12-22-runner-and-automation-runtimes-requirements.md` | R9; R11 keeps the independence of R14 there |
| D97: a controller reads the profiles from its own catalogue directory or the ConfigMap | `docs/dev/architecture.md` | R27 |
| An external local controller runs the tasks of a network server on another computer | `docs/operations/server.md`, `docs/install/server.md` | R29 |

---

## Dependencies / Assumptions

- The owner's computer can reach the git host of each set, the image registry
  and the server.
- The secrets of tasks and automations, and the git access that tasks use to
  clone repositories, stay on the instance: the Pods run without the laptop.
- Verified in the code: `automation.yaml` cannot name a necessary tool, and
  the running controller builds no image. The Kubernetes controller reads the
  profiles directly from the ConfigMap. The server's own local controller
  reads them directly from the catalogue directory. R27 replaces both.
- Every installation starts on a clean system, so nothing is migrated (R17).
- Assumption: R18 follows from R2 and was not discussed separately.
- Assumption: a `narsor-web` in the `passthrough` token mode, which runs on the
  remote side, has no folder. It shows the running version and offers no
  approval. A `narsor-web` on the owner's computer uses the folder, also when
  it runs next to a local server.

---

## Outstanding Questions

### Deferred to Planning

The plan `docs/plans/2026-12-23-2336-feat-approve-catalogue-from-laptop-plan.md`
answers these questions. The questions about host files and the order of the
update no longer apply (R17, R30).

- [Affects R9, R13][Technical] How the server stores versions and activates
  one, and how many versions it keeps in addition to the previous one (R21).
- [Affects R9, R27][Technical] The form in which the controllers get the
  approved profiles from the server, and which version a task gets that was
  created before an activation and starts after it.
- [Affects R7][Technical] When a changed `version` script runs between the
  approval and the build, and how an approval deals with its result.
- [Affects R3][Needs research] How a background check uses SSH keys and
  credential helpers without a prompt that blocks the TUI.
- [Affects R15, R20][Technical] How the local controller gets the consent for
  host files and recognizes the images that the client built.
- [Affects R17][Technical] The order of the update for the server, the
  controller and the clients, and what an old client sees.
- [Affects R3, R19][Technical] What is removed: the server's set loop, its
  routes and SSH host keys, the set secrets, and the one-shot image commands.
- [Affects R19][Technical] What the owner sees when the client is closed
  during a build or a push.
- [Affects R29][Technical] Which code and settings served only an external
  local controller, and whether their removal is a separate change.
