---
date: 2026-12-22
topic: runner-and-automation-runtimes
---

# Separate runtimes for the runner and the automations

## Summary

An instance gets two image definitions: `runtime-runner` for tasks and
`runtime-automation` for automation scripts. Each is a base image and a list
of component names. A component is defined once, brings a tool, a secret or
both, and can be in both lists. The values of its secrets are registered
separately for each runtime.

---

## Problem Frame

Tasks and automation scripts run in one published task image, defined in
`runtime/runtime.yaml`. An agent and an automation need different tools, but
the owner can give a tool only to both.

The values of automation secrets are already separate: they have their own
store, and a task never gets them. The leak is on the component side. Every
secret that a component declares goes to every task. When the owner adds a
component for an automation only (for example `jira`), its tool and its
token reach the agent, which processes untrusted content and can be the
target of prompt injection. The owner can avoid this only by leaving the
secret out of the component and declaring it in each automation.

There are also three places to declare a secret: the image
(`task_image.secrets`), a component and `automation.yaml`. It is not clear
from one place what an image has access to.

---

## The model

```mermaid
flowchart LR
    comp["components<br/>(defined once:<br/>scripts, secret names)"]
    rr["runtime-runner<br/>base + component names"]
    ra["runtime-automation<br/>base + component names"]
    vr["runner secret values"]
    va["automation secret values"]
    task["tasks<br/>(agents and scripts of steps)"]
    aut["automation worker<br/>(all automation scripts)"]
    comp --> rr & ra
    rr -- "published image" --> task
    ra -- "published image" --> aut
    vr --> task
    va --> aut
```

| Secret declared by | Who gets it | Value from |
| --- | --- | --- |
| a component of `runtime-runner` | every task | the runner's store |
| a component of `runtime-automation` | every automation script | the automations' store |
| `automation.yaml` (optional) | the scripts of that automation | the automations' store |

---

## Requirements

**Definitions**
- R1. The owner defines two runtimes in two separate files, called
  `runtime-runner` and `runtime-automation` in this document. Each names one
  base image and an ordered list of component names.
- R2. A component has one definition in its own file in the catalogue, next
  to its scripts. Both runtimes refer to it by name. A runtime file does not
  contain component definitions.
- R3. A component declares an install script, secrets, or both. The install
  script is optional; a component with neither is an error, without
  exceptions.
- R4. A runtime file has no secrets of its own. A secret that no tool owns
  (for example a REST API token or a test database password) is a component
  with a secret and no install script.
- R5. A component from a catalog set can be named in both runtimes, with the
  prefix of its set, and can be a component with only secrets.
- R19. A component works the same way in both runtimes, its host files
  (`home`) included: they are copied for tasks when the component is in
  `runtime-runner`, and for automation scripts when it is in
  `runtime-automation`. The limits of today stay: only the local Docker mode
  copies host files, and Kubernetes refuses a component that has them.
- R20. The built-in component `narsor-cli` is removed. `narsor-cli` is a fixed
  part of the environment of automation scripts in all work modes, and the
  owner does not list it. A script can use it or not.
- R22. The supplied `narsor-cli` is connected to the server of the instance:
  it has the server's address and the token of the run, as today, and the
  script configures nothing. Its version is the Narsor release of the
  instance, not the release that built the image. After an update of Narsor
  the owner does not build the automation image again for it.
- R23. A server installed without the frontend programs also supplies
  `narsor-cli` to automation scripts.
- R21. The tool images (`tools` in `runtime.yaml` and in a profile) are
  removed. A tool comes from a component or from the base image.

**Secrets**
- R6. A component declares the name of a secret and how it is delivered,
  never its value. The owner registers the value separately for each runtime
  that uses the component. The two values can differ.
- R7. A task gets only the secrets of the components of `runtime-runner`,
  in addition to the profile and Git secrets it gets today. It gets no
  secret because a component is in `runtime-automation`.
- R8. Every automation script gets all secrets of the components of
  `runtime-automation`, with no filter for each automation.
- R9. The `secrets` field of `automation.yaml` stays optional and works as
  today in all work modes. When it delivers to the same variable as a
  component, the value of the automation is used.
- R10. The owner can store an automation secret with the same command as a
  runner secret on a local instance, and says which runtime it is for. On
  Kubernetes the two existing Secrets stay.
- R11. Values of all secrets that a script gets are masked in its logs,
  the component secrets included.
- R12. When the value of a component secret is missing in the automations'
  store, automation scripts do not run. The queue view names the secret and
  the action, and no failure is counted. A missing runner secret stops the
  task at its start, as today.

**Check, build and publish**
- R13. Each runtime is checked, built and published separately. The owner
  sees which runtime a proposal, a build or a problem is about.
- R14. A publication of one runtime does not affect the other: a new
  automation image does not make tasks outdated, and a new runner image does
  not replace the automation worker.
- R15. A change that affects only secrets needs a publication, but no image
  build.
- R16. In a work mode with an image, automations need a published
  `runtime-automation`. Without it the queues do not run, show a visible
  reason and count no failure. There is no fallback to the runner image.
  An instance without automations does not need this runtime.

**Process mode and migration**
- R17. In the local process mode no runtime is used. Scripts get their
  secrets only from `automation.yaml`, as today.
- R18. A `runtime.yaml` in the old format is refused with an error that says
  how to move to the two files and to component files. Narsor does not
  convert it and does not read parts of it. The instructions also cover
  `task_image.secrets`, the `narsor-cli` component and `tools`, also in
  profiles.

---

## Acceptance Examples

- AE1. **Covers R2, R6, R7, R8.** Given the component `glab` with the secret
  `gitlab-token` in both runtimes and a different value registered for each,
  when a task and an automation script read `GITLAB_TOKEN`, each gets the
  value of its own runtime.
- AE2. **Covers R3, R4, R7.** Given the component `jira-api` with only the
  secret `jira-token` (variable `JIRA_TOKEN`) in `runtime-automation`, every
  automation script has `JIRA_TOKEN`, and a task does not have it.
- AE3. **Covers R9.** Given a component that delivers `GITLAB_TOKEN` and an
  automation that declares its own secret for `GITLAB_TOKEN`, the scripts of
  this automation get the declared one, and all other scripts get the one of
  the component.
- AE4. **Covers R12.** Given `glab` in `runtime-automation` and
  `gitlab-token` registered only for the runner, the queues wait and show
  that `gitlab-token` is missing for the automations. The runner's value is
  not used. After the owner registers the value, the queues run.
- AE5. **Covers R14.** Given a running automation script, when the owner
  publishes a new `runtime-runner`, the script continues and its worker is
  not replaced.
- AE6. **Covers R16.** Given an instance with only `runtime-runner`
  published, tasks start and queues show that `runtime-automation` must be
  published.
- AE7. **Covers R18.** Given a `runtime.yaml` with full component entries,
  when the owner runs the image check, it fails with the migration
  instructions, and nothing is built or published.
- AE8. **Covers R3.** Given a component with no install script and no
  secrets, the image check reports it as an error and names it.
- AE9. **Covers R20, R22, R23.** Given a local Docker-mode server installed without the
  frontend programs and a `runtime-automation` that does not mention
  `narsor-cli`, a script that calls `narsor-cli task create` with no address
  and no token creates the task on the server of the instance.
- AE11. **Covers R20.** Given an automation whose scripts never call
  `narsor-cli`, its scripts run with no error and no warning about it.
- AE12. **Covers R22.** Given a published automation image and an update of
  Narsor, the next script run has the `narsor-cli` of the new release, with
  no new image.
- AE10. **Covers R21.** Given a profile with `tools: [gh]`, the task does not
  start, and the problem says to add `gh` as a component.

---

## Success Criteria

- The owner gives a tool and its token to automations, and no task can see
  either.
- The owner sees from one list of names what a runtime has access to.
- The owner registers a secret in one step and always knows for which
  runtime.
- Planning does not have to decide who gets a secret, which value is used,
  or what happens when a runtime or a value is missing.

---

## Scope Boundaries

- No choice of an image by repository, workflow or step. `runtime-runner`
  contains the tools for all repositories of the instance.
- No image composed from the needs of the repositories of a task.
- No separate Pod or container for each workflow step.
- No protection of a task's own secrets from the agent in that task, and no
  secrets for only some workflows or steps. This stays in
  `docs/follow-ups/2026-11-21-per-workflow-secrets.md`.
- No isolation between automations in the worker.
- No change to profiles, except that `tools` is removed (R21). Profile
  secrets stay.

---

## Key Decisions

- **Two runtimes, not a general set of named images.** Two solve the secret
  problem without selection rules. Different toolchains stay in one runner
  image until a real conflict appears.
- **A separate automation image.** This reverses the scope boundary "No
  separate 'automation image' next to the task image" of
  `docs/brainstorms/2026-12-22-automation-tools-in-task-image-requirements.md`.
  The rest of that document stays valid.
- **A secret without a tool is a component.** The alternative, a `secrets`
  key in the runtime file, adds a second way to declare a secret. The cost
  is one small file for such a secret. The file holds only the name and the
  variable, and it is not copied into the image.
- **No filter of automation secrets for each script.** In a container it is
  not a security boundary: scripts run as the user of the worker and can
  read all its secrets.
- **`automation.yaml` keeps its secrets.** The process mode has no image, so
  it is the only declaration there. With a separate script user, the filter
  is a real boundary in that mode.
- **No fallback to the runner image.** With it, automations would also need
  values for the agent's secrets, for example the harness token.
- **`narsor-cli` is part of Narsor, not a component.** The built-in component
  is only a name: the build copies the program of the release, and the owner
  can configure nothing. Scripts are free to use it or not, but its natural
  place is next to them, connected to the server that receives their
  effects. It cannot become an ordinary script, because an install script
  has no access to the files of the release. A program copied into the image
  can become older than the server, so the release of the instance supplies
  it when the worker starts, as on Kubernetes today. The mount from the host
  that #258 replaced failed only because a server without the frontend
  programs had no such file; R23 closes that gap.
- **No tool images.** They are a second way to deliver a tool, next to
  components, and no use of them is known. Two abilities are lost: a profile
  can no longer add a tool for only some tasks, and a tool that exists only
  as an image, or behind a login, needs a base image that has it, because
  install scripts get no secrets.
- **The old format is an error.** It has full component entries where the new
  one has names. Reading both would keep two forms of one list.

---

## Dependencies / Assumptions

- Verified in the docs: separate stores for the two groups of values exist
  in the image modes: the token store and `server.observer.secrets_dir`
  locally, `narsor-task-secrets` and `narsor-observer-secrets` on Kubernetes.
- Assumption: one runner image can hold the toolchains of all repositories.
  No conflicting toolchain was named in the discussion.
- Assumption: no running instance uses tool images. The examples in the
  repository do not.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R1, R2][Technical] The final file names and keys.
- [Affects R5][Technical] How a set delivers the definition file of a
  component, and what happens with set components that have only scripts.
- [Affects R6, R8][Technical] How a secret with `file` delivery reaches scripts,
  because all scripts share one `HOME` in the worker.
- [Affects R19][Technical] How host files reach the worker's `HOME`, and
  when they are copied again.
- [Affects R12][Technical] How the controller reports a missing automation
  secret to the queue views on Kubernetes, where it cannot read Secrets.
- [Affects R22, R23][Technical] How the local Docker mode supplies the
  program, and which installation roles must then include it.
- [Affects R21][Technical] The `tool` field of profile secrets, and tasks
  whose pinned environment names a tool image.
- [Affects R13, R14][Technical] The upgrade of the server's published
  record, and the behavior with a controller or client of an older version.
