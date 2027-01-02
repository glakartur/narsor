# Updates

This page tells you what to do before and after an update that changes the
protocol between the processes or the stored data. Updates that are not
listed here need no special order.

## Update to secrets through the server

`narsor-cli secret set`, `remove` and `list` go to the server that the client
uses. The CLI writes no file and runs no `narsor-controller`. The values stay
where they were, so existing values stay valid.

### What changes

| Area | Before | After |
| --- | --- | --- |
| `narsor-cli secret set` | Wrote the local token store of the computer of the client. | Calls the server. Only the owner may use it. |
| New commands | — | `secret remove`, `secret list [--json]`; `secret` alone lists. |
| Protocol | — | Owner routes `PUT`, `DELETE /control/v1/secrets/{runtime}/{name}` and `GET /control/v1/secrets`; the controller claims requests with `POST /controller/v1/secret-requests/claim`. An older controller takes no request: the command waits 30 s and fails. |
| Controller Role | `create` on `secrets`. | Also `patch` on the task Secret and `narsor-observer-secrets`, by name. Chart value `controller.secretWrite` (default `true`). |
| Admission rules | Secrets created by the controller are `Opaque`. | The same rule covers its patches (`UPDATE`). Rules that refuse `UPDATE` on Secrets need an exception for the controller. |

### Update order

1. Update the server, then the controller and the chart (the Role).
   With plain manifests, apply `deploy/kubernetes/controller-rbac.yaml`.
2. Check the admission rules of your site (see the
   [example](cluster-contract.md#example-validatingadmissionpolicies); the
   `rancher-kyverno` profile has the change in `manifests/`).
3. Tell the owners to use `narsor-cli secret set`.

### Rollback

The previous CLI writes the local token store again. The previous controller
ignores the requests. The extra Role right does no harm; set
`controller.secretWrite: false` to remove it.

## Update to the check of one catalogue source

The [*Catalogue* view of the TUI](../user/tui.md#the-catalogue) and the
[**Catalogue** page](../user/web.md#the-catalogue-page) can check and approve
one source alone. The client on the owner's computer keeps the last check of
each source. Nothing is migrated.

### What changes

| Area | Before | After |
| --- | --- | --- |
| `state.json` of an instance on the owner's computer | `last_check`: the last check of everything | Also `checks`: the last check of each source, by the key `own` or `set:<prefix>`. `last_check` stays the last check of everything, and the automatic check counts from it. |
| `narsor-web` routes below `/gateway/v1/catalog` | — | `GET` and the bodies of `POST /consents` and `POST /approve` accept `only`: one source alone. `POST /check` accepts `?source=`. An unknown query parameter of `POST /check` gets `400`. |

### Update order

No order is necessary. The browser page and its routes come from the same
`narsor-web`. A `state.json` without `checks` gives each source the time of
the last check of everything until the next check.

### Rollback

The previous build ignores `checks` and removes it at its next write of
`state.json`. `last_check` stays readable.

## Update to the task egress filter

Every task Pod on Kubernetes gets the [egress filter](task-egress.md): the
init container `egress-init` and the sidecar `egress-filter`. The filter is
on after the update, also in an existing instance, and its list is empty.
The server stores its settings in `task-egress/` of its state. Nothing else
is migrated.

### What changes

| Area | Before | After |
| --- | --- | --- |
| Task egress to external hosts | Limited by the site NetworkPolicy only. | Also by the filter: **tasks reach no external host until the user adds entries** with `narsor-cli egress add`. Tell your users before the update. |
| `images.json` | Five images. | Also `egress-init` and `egress-filter`. `narsor-admin` refuses an `images.json` without them (`images.egress-init is missing`). A mirror needs both. |
| Chart values | — | `images.egressInit`, `images.egressFilter` (from `images.json`), `taskEgress.required`, `backend.egressFilterResources`. `narsor-admin upgrade --images` sets the images. With Helm by hand, pass them at every upgrade. |
| Controller Role | No update right on ConfigMaps. | `get`, `update` and `patch` on the ConfigMap `narsor-task-egress-allowlist`. The chart upgrade grants them. |
| Admission rules | `egress-init` does not exist. | Only `egress-init` may add `NET_ADMIN` and run as root; only `egress-filter` mounts the allowlist. Update the policies of your site (see the [example](cluster-contract.md#example-validatingadmissionpolicies)). |
| `rancher-kyverno` profile | — | The policy has new rules and the `CHANGE-ME` subjects of `site-objects-change-only-by-platform-administrators`. Apply the new `manifests/` before the chart upgrade. |
| Pod Security | — | A namespace with `baseline` or `restricted` refuses `NET_ADMIN`: exempt the user `system:serviceaccount:<instance namespace>:narsor-controller`, not the namespace ([why](task-egress.md#what-the-cluster-must-deliver)). |
| Catalog set file | An unknown key is a problem. | The optional key `egress` (see [The set file](../user/catalogue.md#the-set-file)). An older server refuses a set with it. |
| `backend.yaml` | `run_as_user` may be any UID. | `run_as_user: 65532` is refused: it is the UID of the filter. The optional key `egress_filter_resources` is new. |
| `narsor-admin doctor` | Six outcomes. | Three more: `capabilities-only-in-egress-init`, `egress-filter-required-enforced`, `site-egress-protected`. `quota-fits-task` counts the sidecar. An earlier acceptance has no state for the new ones; accept them after a check if you need to. |
| `server.task_egress.required` | — | New server setting, default `false`. |

### Update order

1. Update the site: the new admission rules and, for `rancher-kyverno`,
   the new `manifests/` (`narsor-admin` applies them on `instance add` only:
   apply them to an existing namespace by hand). Exempt the controller's
   service account from Pod Security when needed.
2. Update the server, then the controller and the images
   (`images.egressInit` and `images.egressFilter` with the controller).
   Update the server first: the controller reads the list from it.
3. Run `narsor-admin doctor <user>`.
4. Tell the users that they fill the list. Optionally set
   `taskEgress.required: true`.

### Rollback

The previous controller starts task Pods without the filter. A required
filter (`taskEgress.required`) and the new Kyverno rules refuse those Pods:
remove `required` first. The previous server ignores `task-egress/` in its
state; the files stay. The entries of a set file with the key `egress`
stop the approval of that set on the previous build.

## Update to the cause of a failed provisioning

The observation of a workload and the record of a loss carry an optional
`cause`: `quota_exceeded`, `image_unavailable`, `unschedulable`, `refused` or
`unknown`. The field is optional, and a cause that a build does not know
reads as `unknown`. Nothing is migrated.

### What changes

| Area | Before | After |
| --- | --- | --- |
| A loss with `quota_exceeded`, `image_unavailable` or `refused` | The resume policy retried it. | No automatic retry. The task shows a failed provisioning at once. |
| Actions of a failed provisioning | *Write to the agent*, *Start again*, *Refresh environment*, *Clone* | *Start again*, *Clone*, *Archive*. See [Failed provisioning](../user/tasks.md#failed-provisioning). |
| Archive of a task with no execution | Refused. | Allowed. |
| Reason of a Pod that cannot start | A runner timeout. | The platform's reason, with its cause. |

### Update order

Update the controller, the server and the clients in any order. An older
client shows the backend message without the cause. An older server ignores
the field and keeps the automatic retries.

### Rollback

The previous build ignores the field. Stored records stay readable.

## Update to the record of an ended working Pod

The report of a lost workload and the loss record carry an optional
`termination` (`exit_code`, `reason`, `message`) and an optional
`runner_problem`. Nothing is migrated.

### What changes

| Area | Before | After |
| --- | --- | --- |
| A working Pod that ended with an error | Stayed beside the reader Pod. | The controller stores how it ended, then deletes it. A reader starts only when no working Pod exists. |
| Runner problem `secret_unavailable` | Resumed up to 5 times. | No automatic resume. One message names the secret, the Secret, the key and the next step. |
| Reader Pod | No role mark. | Label `narsor.dev/role` and annotation `narsor.dev/role-description`. |
| Task details | No end of the Pod. | `narsor-cli`, the TUI and the web show the exit code, reason and last lines. |

### Before the update

A task that is `Interrupted` before the update has no stored end, and its
dead working Pod is the only record of it. The new controller deletes that
Pod at its first pass. To keep the reason, read the log of each ended
working Pod before you update the controller:

```bash
kubectl -n <instance namespace> get pods -l narsor.dev/component=workload --field-selector=status.phase=Failed
kubectl -n <instance namespace> logs <pod>
```

### Update order

Update the server first, then the controller and the clients. An older
server ignores the fields, and an older controller sends none: the task shows
no end and keeps the old resume policy.

### Rollback

The previous build ignores the fields. Stored records stay readable.

## Update to runtime image tags by origin

New runtime images get the tag `<origin>-<hash12>-<id12>`: the origin is
`local` for the owner's runtimes and the set prefix for a set's runtimes. The
tag no longer has the runtime kind; the repository shows it. See
[The image names in a registry](../user/task-image.md#the-image-names-in-a-registry).

- Images that are already pushed keep their old tags and still work. An
  active version stores the reference, and nothing reads the tag back.
- Nothing is re-tagged or removed. Remove old tags in your registry by hand
  if you want to.
- The prefix `local` is now reserved. A set registered as `local` gets an
  entry problem. Register it with another prefix.

## Update to one kept error per automation level

Narsor keeps one error for each level of a queue and automation pair, and
`narsor-server` logs warnings by default. The format of the error files does
not change. Nothing is migrated.

### What changes

| Area | Before | After |
| --- | --- | --- |
| Kept errors of a pair | The last 20 failed or lost runs | One for the runs with no entry, and one for each entry. A successful run at the same level deletes it. The error of an entry is deleted when the entry leaves the queue. See [States, failures and changes](../user/automations.md#8-states-failures-and-changes). |
| Old error files | — | The surplus files of a pair are deleted at the next write or clear of that pair |
| Default log of `narsor-server` | Off | `warn`. `log_level: off` or `RUST_LOG` override it. See [Server log](server.md#server-log). |
| Log of a failed or lost run | — | One warning with the last 20 lines of masked stderr |

The log now carries masked script output. Give access to the log only to
the people who can read the state of the control plane.

### Update order

No order is necessary. There is no migration step.

### Rollback

The previous build reads the remaining error files as they are. The deleted
error files do not come back. To get the silent server again, set
`global.log_level: off`.

## Update to runtime image repositories by kind

An approval pushes each runtime image to the repository of its kind, below
the same registry prefix. The reference of a pushed image keeps its tag. The
digest still pins the image. See
[The image names in a registry](../user/task-image.md#the-image-names-in-a-registry).
Nothing is migrated.

### What changes

| Area | Before | After |
| --- | --- | --- |
| Repository of `runtime-runner` | `<prefix>/narsor-task-image` | `<prefix>/narsor-runner-image` |
| Repository of `runtime-automation` | `<prefix>/narsor-task-image` | `<prefix>/narsor-automation-image` |
| Reference in the active version | `<prefix>/narsor-task-image@sha256:<digest>` | `<prefix>/<repository>:<tag>@sha256:<digest>` |
| Image of a Kubernetes task Pod and automation worker Pod | `<repository>@sha256:<digest>` | The reference as it is, with its tag |

### Before the update

1. On a registry that needs a repository before a push (for example Amazon
   ECR), create `<prefix>/narsor-runner-image` and
   `<prefix>/narsor-automation-image`.
2. Give the users who approve the catalogue push access to both
   repositories.
3. Give the pull credentials of the cluster read access to both
   repositories. On some registries (for example GitHub packages), a new
   repository is private.
4. When an admission policy of your cluster allows images by repository
   name, allow both names.

### After the update

The images that you approved before the update keep running. The next
approval rebuilds each runner and automation image (the owner's and those of
sets) that is still in `<prefix>/narsor-task-image` and pushes it to the
repository of its kind. The build reason is `the image is in an old
repository`. An image that did not change is kept only when it is already in
the repository of its kind. A runtime without installed components runs its
base image as it is and is not rebuilt. An automation worker Pod runs the new image after
that approval. Delete the
old repository `<prefix>/narsor-task-image` only when no task uses its
images: refresh the environment of each task
(`narsor-cli task refresh-env <task>`) first.

### Rollback

An older controller reads the new reference: it runs the image as
`<repository>@sha256:<digest>`. An older client pushes to
`<prefix>/narsor-task-image` again.

## Update to the runtimes named in the set file

The sync of a catalog set no longer reads `runtime/runner.yaml` and
`runtime/automations.yaml` at the fixed paths of the repository root. The set
file names the runtime files in the `runtimes` map (see
[Runtimes of a set](../user/catalogue.md#runtimes-of-a-set)). Nothing is
converted and there is no fallback.

Before you approve sets after the update, the author of each set that brings
runtimes must add `runtimes:` to the set file:

```yaml
runtimes:
  runner: runtime/runner.yaml
  automation: runtime/automations.yaml
```

A set whose set file has no `runtimes` syncs with no runtime files. Its tasks
and scripts then use the runtimes of the owner after the next approval.

Update the clients that approve before you add `runtimes:` to a set file: an
older client refuses a set file with `runtimes` as an unknown key. Before you
roll back to the previous version, remove `runtimes:` from every set file and
move the runtime files to `runtime/runner.yaml` and `runtime/automations.yaml`
in the repository root.

## Update to the runtimes of catalog sets

A catalog set can bring a runner runtime and an automation runtime that its
set file names (see [Runtimes of a set](../user/catalogue.md#runtimes-of-a-set)). A task
record has a new optional field, `runtime`: the set whose runner runtime the
task uses. The run in progress of an automation has a new optional field,
`runtime`: the automation runtime whose worker claimed the run. The messages
between server, controller and workers have new optional fields. A message
without them reads as before. Nothing is converted.

### What changes

| Area | Before | After |
| --- | --- | --- |
| A set with runtime files | The files are not copied | The files are copied, checked, and built at an approval |
| Image of a task | The owner's task image | The image of the runtime chosen for the task |
| Automation workers | One | One for the owner and one for each set with an automation runtime |

### Update order

1. Update the server.
2. Update the controllers and the clients. An older controller runs every task
   and script with the owner's runtime and starts no worker for a set. When
   an automation of the owner's worker declares `secrets:`, every script of
   that worker waits until you update its controller.
3. Approve a set runtime only after you update every client. An older client
   cannot read a catalogue version whose images include a set runtime:
   `narsor-cli catalog` commands of that client fail on such a version.

### After the update

A set without runtime files behaves as before. Name the files in the set file, then
run `narsor-cli catalog approve --sets`. Tasks of that set that exist already
are outdated: `narsor-cli task refresh-env <task>` moves them to the new image.

### Rollback

The previous server and client cannot read a catalogue version whose images
include a set runtime: the previous server does not start when the active
version has one. Before you install the previous version:

1. Remove `runtimes:` from the set file of every set.
2. Run `narsor-cli catalog approve --sets`. The active version then has only
   the owner's images.

Then install the previous version. It ignores the field `runtime`: every task
and script uses the owner's runtime again. Delete the Pods or containers
`narsor-automation-worker-set-<prefix>-w` that are left.

## Update to catalog sets keyed by their prefix

In `{catalog}/catalog-sets.yaml`, `sets` is now a map. The key of an entry is
the prefix of the set. The list form is not read. Nothing is converted. See
[Register a set](../user/catalogue.md#register-a-set) for the format.

### What changes

| Area | Before | After |
|---|---|---|
| `sets` in `catalog-sets.yaml` | A list of entries, each with a `prefix` field | **Breaking:** a map: `team:` and its fields. A list is a parse error of the file. |
| `prefix:` inside an entry | The prefix | An unknown field: the file does not parse |
| A prefix that occurs twice | A problem of the entry | A parse error of the file that names the prefix |

### Before or after the update

Rewrite `catalog-sets.yaml` in your catalogue folder to the map form. Run
`narsor-cli catalog check` to see every problem.

### Update order

1. Update the server and every client together. A newer client writes the map
   form, which an older server cannot read at an approval. An older client
   writes the list form, which a newer server refuses.
2. Rewrite the file, then approve the full catalogue with
   `narsor-cli catalog approve`, without `--without`.

### After the update

A version that you approved before the update has a list-form file. Do not
restore it: a restore does not check the version again. On the server, such a
file allows no credentials for a set, and an automation of a set that declares
secrets does not run. To go back, rewrite the file and approve it.

### Rollback

Install the previous version. Then restore the version that you approved before
the update, or write the list form again and approve it.

## Update to the forced archive of a stuck task

`narsor-cli task archive TASK --force` archives a task in every state. The
wire fields are additive. Nothing is converted.

### What changes

| Area | After |
| --- | --- |
| Owner command `archive` | Takes the optional field `force`. `force` with another command is refused with `400 force_not_applicable`. |
| Archive record | `forced` is `true` after a forced archive. |
| Task summary | `observation.summary.remaining` lists the parts that an archive has not deleted, with a removal command for each. |
| History outcome | Has `forced`. The CLI, the TUI and the web UI show ` (forced)`. |

### Update order

1. Update the server (control plane).
2. Update the controllers.
3. Update the clients.

An older server ignores `force` and refuses the archive of a task that is not
at a terminal state with `action_unavailable`. The command says to update the
control plane first. The task does not change. An older controller does not
report `remaining`: the command then prints that the controller has not
reported what remains.

### Rollback

Install the previous version. A task that is archiving by force then finishes
as an archive, but the previous version does not know `forced`. At a gate, it
can run the gate's `out` scripts once, and the task can lose the marker. To
prevent this, wait until no task is archiving by force before you roll back.
A client that does not know `forced` shows the outcome without the marker.

## Update to a stop that cancels the exit of a gate

*Stop* at a gate that watches a queue now cancels an exit that the task has not
taken, and ends the gate's scripts at once. *Pause* keeps the exit, as before.
Nothing is converted.

### What changes

| Area | Before | After |
|---|---|---|
| *Stop* at a watched gate with a chosen exit | The exit stayed, a new choice was refused, and the task could not continue | The exit is cancelled, and you choose again |
| A script of the gate that runs at the stop | Ran to its end | Killed by the automation worker, without a failed attempt |
| A task that is blocked now | Refused every new choice | A new choice at the stopped task replaces the old exit. No other step is necessary. |
| `out` scripts | Ran once for each exit | Can run again for the same episode, after a stop |
| An owner command whose idempotency key starts with `stop-pause:` | Accepted | Refused with `400 reserved_idempotency_key` |

### Update order

1. Update the server.
2. Update the controllers, the automation worker and the clients in any order.
   An older worker lets a script of a stopped gate run to its end; the server
   refuses its result. A newer worker with an older server works as before.

The task summary has an optional field `owner_stop` (`true` while the owner's
stop holds the task; absent when `false`). A client that reads a summary
without it takes `false`: it offers the answer of a stopping gate as before,
and the server refuses it.

### Rollback

Install the previous version. It ignores the new field of the task record
(`owner_stop`): the scripts of a gate that was stopped can then run again before
you continue the task.

## Update to the approved catalogue only

The server reads catalogue files only from the versions that you approve, and
every route that changed a single item is gone. **Until the first approval the
instance refuses new tasks, and tasks that wait stay in the queue.** Nothing is
converted.

### What changes

| Area | Before | After |
|---|---|---|
| `server.catalog` | The folder that the server read, by default the root | **Breaking:** not read; a warning at start. Move the value to `client.catalog`. |
| `client.catalog` not set | The folder of `server.catalog` | `catalog` below `global.root` |
| `~/.config/narsor/workflows/` | A second place for workflows | **Breaking:** not read. Move the files to `workflows/` of your catalogue folder. |
| A task without an approved catalogue | Used `server.catalog` | A new task is refused with ``no catalogue is approved on this instance yet: approve one with `narsor-cli catalog approve` ``. A task that exists waits with `waiting for an approved catalogue (narsor-cli catalog approve)`. |
| Catalog sets | The server fetched them every day with the `secret` of the registration | Your computer fetches them with your own git access. `secret` is not used for a fetch. |
| `/control/v1/catalog-sets` and its routes, `PUT` of `/control/v1/task-image` and `/control/v1/automation-image`, `POST` and `DELETE` of `/control/v1/repositories` | Changed one item | **Breaking:** unknown routes (`404` or `405`) |
| `narsor-controller local image check`, `build` | Checked and built an image | **Breaking:** gone. `narsor-cli catalog check` and `catalog approve` |
| Images with only the label `io.narsor.controller` | Removed by the controller when nothing used them | Never removed by Narsor |
| Instance chart: `narsor-catalog` | Seeded, and copied at each start of the server | Not rendered and not read. An existing one stays in the cluster. |
| Instance chart: `server.catalogInit` | Resources of the init container `catalog` | `server.secretsInit`, of the init container `observer-secrets`. The old value is ignored. |
| Instance chart: `catalog.files` | Extra keys of `narsor-catalog` | Ignored |
| Request body that a proxy must let through | No requirement | 48 MiB, for an approval (see [the proxy rules](server.md#network-mode)). The gateway chart sets it for ingress-nginx. |
| Role of the Kubernetes controller | Could read events | Cannot: it never did |
| Example admission rules | No rule for ConfigMaps | The controller creates and deletes only `narsor-component-*`, and a task Pod mounts only these. The older examples accept the component files, but do not limit the controller. |
| `frontend` install role | Also `narsor-controller` | `narsor`, `narsor-cli`, `narsor-web`. The installer leaves an existing `narsor-controller` in place: delete it when no server runs on that computer. |

### Before the update

1. Save the catalogue of the instance. On your own computer or a server, it is
   the folder of `server.catalog`. On Kubernetes, copy it from the volume of the
   server, where it has the layout of a catalogue folder, also with the
   repositories of `repo add`:

   ```bash
   mkdir -p ~/.narsor/catalog
   kubectl -n narsor-u-alice exec deploy/narsor-server -c server -- \
     tar -C /var/lib/narsor/catalog --exclude=./sets -cf - . | tar -C ~/.narsor/catalog -xf -
   ```

2. Copy your runtime files (`runtime/`) from your computer into the same folder.
3. Delete a `sets/` folder from it. A folder of an owner has only the
   registration, `catalog-sets.yaml`.

### Update order

1. Update the server, the controllers and the clients together: the versions
   cannot be mixed.
2. When your cluster uses the example admission rules, install the current ones
   (see [Cluster contract](cluster-contract.md)).
3. In the configuration of your computer, set `client.catalog` to your folder and
   delete `server.catalog`. When neither was set, the catalogue was the root
   itself: move `workflows/`, `profiles/`, `repositories/`, `automations/`,
   `queues/`, `runtime/` and `catalog-sets.yaml` to `catalog/` below it.
4. For values of your own in the instance chart, rename `server.catalogInit` to
   `server.secretsInit` and delete `catalog.files`.
5. Make the first approval:

   ```console
   $ narsor-cli catalog check           # asks for your consent to fetch the sets
   $ narsor-cli catalog approve --sets
   ```

   The approval refuses a file that cannot be used, and names it. Correct it,
   then approve again. It also builds the images: the instance does not take over
   the images that were published before.

The waiting tasks and the queues go on by themselves.

### After the update

Delete what nothing reads any more, after the first approval:

| Where | What |
|---|---|
| Computer of the server, `{state}/narsor-server/` | `task-image.json`, `automation-image.json`, `catalog-sets/` |
| Your computer, `{state}/` | `narsor-image/` |
| Kubernetes | `kubectl -n narsor-u-alice delete configmap narsor-catalog`; `catalog/` on the volume of the server |
| The Docker daemon of a local controller | Old images, when no task uses them: `docker image ls --filter label=io.narsor.controller` lists them |

A container of a task that exists can still need an old image. Refresh the
environment of such a task before you delete its image
(`narsor-cli task refresh-env <task>`).

### Rollback

Before you delete anything of the table above, install the older version and
restore `server.catalog`. The older version reads its folder and its published
images again, and ignores the approved versions. A task that was created or
refreshed after the update keeps the image of its environment.

## Update to the approval in the terminal

`narsor-cli` compares your catalogue folder with the approved catalogue,
builds the images and activates both together. See
[`catalog`](../user/cli.md#catalog).

| Before | After |
|---|---|
| `narsor-cli image check` | **Breaking:** gone. `catalog check` looks for new versions, and `catalog diff` has the exit code `3` when something waits. |
| `narsor-cli image build`, `image publish` | **Breaking:** gone. `catalog approve` builds and activates. It needs a terminal. The registry of `--push` is the setting `client.image.registry`. |
| `narsor-cli image skip` | **Breaking:** gone. The answer `s` in `catalog approve` |
| `narsor-cli catalog-set list`, `update`, `check` | **Breaking:** gone. `catalog status`, `catalog check`, `catalog approve --sets` |
| `narsor-cli catalog-set forget-host-key` | **Breaking:** gone. The problem of the set names an `ssh-keygen -R` command. |
| `narsor-cli repo add` and `repo remove` changed the instance | **Breaking:** they change your folder, and the change needs an approval. |

A build that waits for publication from `image build` is not taken over:
publish it before the update, or approve the catalogue after it.

## Update to component files from the server

The controller gets the profile, the published image and the files of the
components from the server, in one answer, and reads no catalogue of its own.

| Area | Before | After |
|---|---|---|
| `home` of a component | Copied files of the controller's computer | **Breaking:** refused. Put the files in the folder `files/` of the component and copy them in a [`start` script](../user/local-docker.md#the-start-script-and-its-files). |
| Published image with `home` | Copied the files | **Breaking:** the record is not readable. Publish an image without `home` before the update. |
| `controller.local.catalog` | The controller's catalogue directory | Not read |
| `catalog_dir` of `backend.yaml` | The mount of `narsor-catalog` | **Breaking:** the controller does not start. Delete the key. |
| Rights of the Kubernetes controller | None on ConfigMaps | `list`, `create` and `delete`; without them no task whose component has files starts |
| A profile edit in `narsor-catalog` | Reached the controller without a restart | Restart `narsor-server` |
| A local controller for a server on another machine | Ran with restrictions | **Breaking:** refused at start (see [An external local controller](server.md#an-external-local-controller)) |
| `controller.local.remote_repositories` | Chose which repository addresses such a controller cloned | Not read |
| `--remote-repositories`, `--accept-host-home` and `--allow-env` of `narsor-controller local` | Options of such a controller | **Breaking:** unknown options; the controller does not start. Delete them from your start command. |
| `narsor-cli repository-address` | Approved the repository addresses of such a controller | **Breaking:** the command is gone. Delete `repository-addresses.json` and the folder `environments/` in `{state_root}/narsor-controller-local/`; nothing reads them. |

Update the server, the controllers and the runtime image together: an older
controller asks for a route that is gone, so its tasks do not start. On
Kubernetes, delete `catalog_dir` from `backend.yaml` before you start the new
controller; the chart does not change that ConfigMap after the installation.

## Update to the repository credential for the task's git

A repository's `git_credential` is now the git access of the whole task to
that repository: every agent and the conductor fetch and push with it (see
[The task's own git](../user/catalogue.md#the-tasks-own-git)). Running and
resumed tasks get it at their next start. Nothing is migrated.

### What changes

| Area | Before | After |
|---|---|---|
| `git_credential` | Used for the clone only | Used for the clone and for every later git command of the task in that repository, for the remote's host only |
| A credential helper of your own for the same host (`gh auth setup-git`, `glab auth setup-git`) | Answered the task's `git push` | Replaced by the repository's secret for that host |
| The conductor in chat mode | No credentials | The same git access as the agents, also in its own clones |
| An SSH key secret | Copied during the clone, on task storage | Copied for each `ssh` run into the workload's temporary folder; needs OpenSSH 8.4 or later in the task image |

### Before the update

A task whose workflow pushes with `gh auth setup-git` or `glab auth
setup-git` and whose `git_credential` can only read **cannot push** after
its next start. Give the `git_credential` of every repository that a
workflow pushes to write access to that repository, or let it push through
the same token: store that token as the `git_credential`.

### Update order

1. Widen the `git_credential` secrets as above.
2. Update the controllers and the runtime bundle. The server does not
   change.

### Rollback

An older runner leaves the entries in each repository's `.git/config`: the
task keeps fetching and pushing with the secret while it stays mounted at
the same path. Remove the entries with
`git config --unset-all credential.<url>.helper`, `core.sshCommand` and
`ssh.variant` if the task must lose the access.

## Update to separate runtimes for tasks and automations

Tasks and automation scripts no longer share one image and its secrets. Each
has a [runtime](../user/task-image.md) with its own definition, published
image and secret values: `runtime-runner` and `runtime-automation`. This
update is **breaking**, and nothing is converted: you move the definition by
hand.

> **Warning:** in the Docker mode and on Kubernetes, **all queues wait** after
> the update until you publish `runtime-automation` and store its values.
> Nothing counts as a failure during this time. Tasks that run continue, and
> new tasks use the published task image.

### What changes

| Area | Before | After |
|---|---|---|
| Definition | `{catalog}/runtime/runtime.yaml` with `task_image` | `runtime-runner.yaml`, `runtime-automation.yaml` and one `components/<name>/component.yaml` for each component (see [The runtime definitions](../user/local-docker.md#the-runtime-definitions)). **Breaking:** a `runtime.yaml` that is still there is refused, also next to the new files. |
| `task_image.secrets` | Secrets for every task | A component with only a secret |
| `tools` in `runtime.yaml` and in a profile | Tool images | **Breaking:** refused. Use a component, or a base image that has the tool. |
| Script of a catalog set | `install: { set: team/glab/install.sh }` | The name `team/glab` in `components`. The set must supply a `component.yaml`. |
| New secret of a set component | Not possible | Needs your consent in a manual check (see [Consent](../user/cli.md#consent)) |
| Image of automation scripts | The task image | The image of `runtime-automation` |
| `narsor-cli` for scripts in the Docker mode | The component `narsor-cli` of the task image | Narsor supplies it. **Breaking:** the component is refused. The install role `server` installs `narsor-cli`. |
| `narsor-cli image build`, `publish`, `skip` | No runtime | **Breaking:** `--runtime runner` or `--runtime automation` is required. |
| `narsor-cli image check` | The task image | Both runtimes, or the one of `--runtime` |
| `--runtime <FILE>` of `image check` and `image build` | Named the definition file | **Breaking:** `--definition <FILE>`, together with `--runtime <RUNTIME>` |
| `narsor-cli secret set <name>` (and `narsor-controller local secret set`) | Wrote to the token store | **Breaking:** `--runtime` is required. `automation` writes to the secrets directory of the automations. |
| `server.observer.secrets_dir` empty | No secrets | `{state}/narsor-automation-secrets`, for the automations and for the fetch secrets of catalog sets |
| Component secrets for scripts | None | Every script gets the secrets of `runtime-automation` |
| Local process mode, `placement: server` | Tasks also got the component secrets of a published image | Tasks get only the secrets of their profile and Git. Scripts get only those of their `automation.yaml`. |
| Changed automation secret on Kubernetes | Applied to the next worker Pod | Reaches the next script; do not delete the Pod |

### Before the update

1. Publish a build that waits for publication (`narsor-cli image publish`), or
   build again after the update. After the update the server refuses a
   waiting build with `tools` or `task_image.secrets`, and the client drops
   it.
2. Copy `{catalog}/runtime/` to a place outside the catalogue. A rollback
   needs it.
3. On Kubernetes, add the secrets of the future `runtime-automation`
   components to `narsor-observer-secrets`.

### Update order

Update the server, the controllers and the clients **together**, in this
order:

1. Server.
2. Controllers. With an older controller the scripts wait with
   `the automation worker is older than this server …`.
3. Clients: `narsor-cli`, `narsor`, `narsor-web`, and the `narsor-controller`
   next to them. An older client cannot publish `runtime-automation`.

### After the update

1. Split `runtime.yaml` in `{catalog}/runtime/`. The scripts of a component
   go to its folder, and their paths are relative to that folder:

   | From `runtime.yaml` | To |
   |---|---|
   | `task_image.base` | `base` of both runtime files |
   | the names of the components | `components` of `runtime-runner.yaml`, and of `runtime-automation.yaml` for those that your scripts call |
   | `install`, `version`, `secrets` of a component | `components/<name>/component.yaml` |
   | `home` of a component | the folder `files/` and a `start` script (see [The start script and its files](../user/local-docker.md#the-start-script-and-its-files)) |
   | each entry of `task_image.secrets` | a component with only this secret |
   | the component `narsor-cli` | nothing: delete it |
   | `tools` | a component for each tool |

   Then delete `runtime.yaml`.
2. Delete `tools` from every profile (`{catalog}/profiles/`; on Kubernetes the
   `profile-…` keys of `narsor-catalog`). A task with such a profile does not
   start.
3. Store the values of the automations. If `server.observer.secrets_dir` is
   set, the values that are there stay. A component secret needs its value
   here too, also when the tasks use the same name:

   ```console
   $ narsor-cli secret set gitlab-token --runtime automation < automation-token.txt
   ```

   On Kubernetes, use the Secret `narsor-observer-secrets`.
4. Check, build and publish both runtimes (with `--push <PREFIX>` when the
   controller needs a registry image). `--force` also accepts what catalog
   sets ask for: read the output before you build.

   ```console
   $ narsor-cli image check --force
   $ narsor-cli image build --runtime runner
   $ narsor-cli image build --runtime automation
   ```

   The queues start after the second publication. `narsor-cli queue list`
   shows the reason if they still wait.
5. Refresh or close **all** open tasks. A task keeps the secrets of its old
   environment until then, those of the automations included. The build lists
   only the stopped tasks. Pause a running task first:

   ```console
   $ narsor-cli task pause <task>          # only when the task runs
   $ narsor-cli task refresh-env <task>
   $ narsor-cli task resume <task>
   ```

6. Delete the values that only automations use from the store of the tasks: the
   files in `{state}/narsor-controller-local/secrets/`, on Kubernetes the keys
   of `narsor-task-secrets`. Do this after step 5: a task that still names a
   missing secret does not start.
7. Replace each token of the automations that was a secret of the old task
   image. Agents could read it. Make a new token at the provider, store it
   with `--runtime automation`, and revoke the old one.

### Rollback

An older version reads only `runtime/runtime.yaml` and knows one published
image.

1. Move the new runtime files out of `{catalog}/runtime/` and put the copy of
   the old directory back. Put `tools` back in the profiles that had it.
2. Set `server.observer.secrets_dir` to `{state}/narsor-automation-secrets`,
   if it was empty: an older version has no default directory.
3. Install the older version of the server, the controllers and the clients.
4. Build and publish the task image again. The scripts run in it again, so it
   needs their tools and, in the Docker mode, the component `narsor-cli`.
5. Put the values that you deleted back into the token store or
   `narsor-task-secrets`, and refresh the open tasks.

The older version ignores `automation-image.json` and
`narsor-image/automation/`.

## Update to automations in the task image

> **Note:** when you update past this version, scripts do not run in the task
> image but in one of their own, and the component `narsor-cli` is refused.
> Then do only steps 2 to 5 below, and prepare the images as
> [Update to separate runtimes for tasks and automations](#update-to-separate-runtimes-for-tasks-and-automations)
> describes.

On Kubernetes and in the local Docker mode, automation scripts run in the
published task image, in a Pod or a container of their own (see
[Where the worker runs](observer-worker.md#where-the-worker-runs)). In the
local process mode nothing changes. Nothing is migrated: the Secret
`narsor-observer-secrets`, `server.observer.secrets_dir` and the scripts stay.

### What changes

| Area | Before | After |
|---|---|---|
| Where scripts run | In the server's process tree, on Kubernetes in the server's container | On Kubernetes and in the Docker mode: in the Pod `narsor-automation-worker` or one container, from the published task image |
| Tools of a script | The server image (`curl`, `jq`, `git`), or the host | The task image |
| `narsor-cli` for scripts in the Docker mode | Next to the server | The component `narsor-cli` of the task image; removed again by the [update to separate runtimes](#update-to-separate-runtimes-for-tasks-and-automations) |
| No published task image | Scripts ran | Scripts wait; the queue views show the reason |
| Instance chart | `server.observer.insecure_same_user: true` | `server.observer.placement: task_image` |
| Controller Deployment | — | `NARSOR_POD_NAME` and `NARSOR_POD_UID` from the downward API |
| Server URL of a Kubernetes controller, when `server.internal.bind` is set | The public or the internal URL | The internal URL, or `server.observer.placement: server` |
| Release archive of the static programs | `narsor-runner-linux-x86_64-musl.tar.gz`, with `narsor-runner` | `narsor-runtime-linux-x86_64-musl.tar.gz`, also with `narsor-observer-worker` and `narsor-cli` |
| Admission rules of the cluster | `narsor.dev/component`: `workload`, `reader` | Also `automation-worker`, for the exact Pod name (see [the cluster contract](cluster-contract.md)) |

### Update order

1. Only when you stop at this version: make sure that the task image has the
   tools that your scripts call (`curl`, `jq`, `glab`, …), and publish it. In
   the Docker mode the scripts
   also need the component `narsor-cli`: update the programs on the computer
   that builds the image first, because an older `narsor-controller` refuses a
   component without `install`. Without the component, a script that calls
   `narsor-cli` fails.
2. On a cluster with admission rules for the controller's Pods, add the rules
   for `narsor-automation-worker` from [the cluster contract](cluster-contract.md).
3. If `server.internal.bind` is set and a Kubernetes controller uses the
   public URL of the server, give it the internal URL, or set
   `server.observer.placement: server`. If you download the archive of the
   static programs yourself, use its new name.
4. Update the server.
5. Update the controllers. `narsor-admin upgrade` and `helm upgrade` update
   both. With the plain manifests, add the two variables of
   `deploy/kubernetes/controller.yaml`. While the server is newer than its
   controller, the server runs the scripts itself, but not with the chart's
   `placement: task_image`: then they wait.

### Rollback

An older server runs the scripts itself again. It refuses a configuration with
`server.observer.placement`: remove the setting, and set
`server.observer.script_user` or `insecure_same_user`. Delete a Pod
`narsor-automation-worker` that is left; an older controller does not know it.

## Update to Git access to any host

Catalog sets and task clones accept `https://` and SSH remotes to any host,
with a token, a user name and password, or an SSH key (see
[Git access](../user/catalogue.md#git-access)). A local controller that
serves a server on another machine makes a task wait for your approval of
each repository address (a later version refuses such a server: see
[Update to component files from the server](#update-to-component-files-from-the-server)). Nothing is
migrated: a token secret keeps working as it is.

### What changes

| Area | Before | After |
|---|---|---|
| Set `url` and set repository `remote` | `https://` to a public host only | `https://` or SSH to any host |
| Set fetch | Stopped past 100 MiB; 120 s for every git command | One commit, no size limit; 10 min for the fetch step, 120 s for the other steps |
| Fetch `secret`, `git_credential` | A token | A token, a user name and password, or an SSH key |
| SSH host keys | — | Recorded at the first connection: by the server for sets, by the controller for tasks. A changed key stops the fetch or the clone. New commands: `narsor-cli catalog-set forget-host-key`, `narsor-cli ssh-host-key forget`, `narsor-controller kubernetes ssh-host-key forget`. |
| A task clone from a disk path, `file://`, `http://` or `git://` remote | Cloned on a trusted controller | Refused on every controller |
| A local controller for a server on another machine | `https://` to a public host only; `--accept-host-home` turned the address and git rules off | `controller.local.remote_repositories`: `approve` (default) or `trust`. `--accept-host-home` affects only the HOME and the harness logins. |
| Process work mode | No `git_credential` | `git_credential` from the token store |
| Docker and Kubernetes task clones | A `known_hosts` file in the private HOME was used | Only the controller's recorded host keys are used |
| Images | No OpenSSH | `openssh-client` in the server, controller and task base images |

### Update order

1. Rebuild a task image of your own with `ssh` (Debian:
   `openssh-client`) if its tasks clone over SSH, and publish it.
2. Update the server. An older `narsor-cli` has no
   `catalog-set forget-host-key`.
3. Update the controllers, and `narsor-cli` next to each local
   controller. On a computer whose controller serves a server on another
   machine, choose the mode before you start it: with `approve`, the first
   task of each address waits until you run
   `narsor-cli repository-address approve '<address>'`.
4. Change a repository whose `remote` is a disk path or a `file://` URL to
   an `https://` or SSH remote, or to a `path:` workspace.

### Rollback

An older version ignores the new files: `known_hosts` and `ssh-keys/` in
`{state}/narsor-server/catalog-sets/`, and `ssh/known_hosts` and
`repository-addresses.json` in `{state_root}/narsor-controller-local/`.
Before you roll back, change the sets with an SSH `url`, a host on a
private network or a secret that is not a token back to `https://` and a
token: an older server cannot fetch them, and the set keeps its previous
copy.
An older hand-started controller for a server on another machine clones
again only `https://` addresses to public hosts, with no approval.

## Update to the wait for Docker on the controller

A local Docker-mode controller checks its Docker daemon in the background and
reports in every heartbeat whether it answers. While it does not, the server
holds new tasks and resumes, and the clients refuse **Build** (see
[When Docker does not answer](../user/local-docker.md#when-docker-does-not-answer)).
Nothing is migrated.

### What changes

| Area | Before | After |
|---|---|---|
| Controller heartbeat | The daemon id, read at start and at environment assembly while none was known. With Docker down at start, no image capability. | Also `docker_answers`. The daemon id is read again at every successful check; a failed check keeps the last one. |
| A new task, or a resume of a `Stopped` task, while Docker does not answer | Admitted; the start failed or waited in `Starting`. | Waits in the queue with `docker_not_answering` (`waiting for Docker on the controller`). |
| A due automatic resume while Docker does not answer | Resumed; the start failed and used an attempt. | Waits and uses no attempt. |
| **Build** while Docker does not answer | Refused as "not connected", or built for a target from an old daemon id. | Refused with `Docker on the controller does not answer; start Docker there and try again.` |
| Task image status (`GET /control/v1/task-image`) | — | A new optional field `docker_answers`. |

### Update order

1. Update the server. An older controller does not send `docker_answers`,
   so no task waits for Docker.
2. Update the controllers. An older server ignores `docker_answers` and
   keeps the last daemon id.
3. Update the clients: `narsor-cli`, `narsor`, `narsor-web`.

> **Warning:** a client that does not read unknown queue reasons as
> `Unrecognized` cannot read a task summary with `docker_not_answering`.
> Update the clients right after the controllers.

### Rollback

The controller record keeps one new optional field, `docker_answers`. An
older server ignores it and drops it at the next save. An older server admits
tasks while Docker does not answer, and those starts fail as before.

## Update to the published task image

The task image is no longer read from the catalogue of the instance. The
owner builds it on their own computer and publishes it through the server
(see [The runtime images](../user/task-image.md)).
The definition and the `image` commands below have another form after the
[update to separate runtimes](#update-to-separate-runtimes-for-tasks-and-automations).
The runtime bundle of Kubernetes task Pods comes from the Narsor release.
Nothing is migrated.

### What changes

| Area | Before | After |
|---|---|---|
| Task image of a new task | `task_image` of `runtime/runtime.yaml` in the catalogue of the instance: the local Docker controller built it, Kubernetes used `task_image.built`. | The image that the owner published (`PUT /control/v1/task-image`). Until the first publication a new task waits with `waiting for a task image to be published (narsor-cli image build)`. |
| Local Docker mode | The controller checked the versions every `controller.local.docker.update_interval` and rebuilt the image by itself. | The controller builds nothing. The clients check and propose a build; nothing is built without the owner's confirmation. |
| Kubernetes runtime bundle | `bundle` of `runtime.yaml` in `narsor-catalog`, seeded once. | `NARSOR_RUNTIME_BUNDLE` of the controller, which the chart sets from `images.runtime` at every upgrade. |
| `narsor-catalog` | Seeded with `runtime.yaml`. | No `runtime.yaml` key. A key that is still there is ignored. |
| `runtime.yaml` on the owner's computer | `bundle` and `task_image.built` were read. | Both keys are refused with a message that says to delete them. |
| Instance chart | `images.taskBase` was required. | `images.taskBase` is gone. `narsor-admin doctor` probes with the runtime bundle. |
| CLI | `image refresh`; `image build --push PREFIX [--user UID:GID]` wrote `task_image.built`. | `image check`, `image build [--push PREFIX]`, `image publish`, `image skip`. `image refresh` and `--user` are usage errors (exit code 2). |
| Settings | `controller.local.docker.update_interval`. | `client.image.check_interval` and `client.image.registry`, `web.image_check`. The old key gives a warning at start. |
| `frontend` install role | `narsor`, `narsor-cli`, `narsor-web`. | Also `narsor-controller`, which checks and builds the task image. |

### Update order

1. Update the server.
2. Update the controllers. On Kubernetes, `narsor-admin upgrade` or
   `helm upgrade` sets `NARSOR_RUNTIME_BUNDLE`. With the plain manifests,
   set `NARSOR_RUNTIME_BUNDLE` in `deploy/kubernetes/controller.yaml`. An
   older controller reports no image capability, so no task waits for it.
3. Update the clients on the owner's computer: `narsor-cli`, `narsor`,
   `narsor-web` and `narsor-controller`.

### What the owner does

1. Delete `bundle` and `task_image.built` from the local
   `runtime/runtime.yaml`.
2. Build and publish the task image:

   ```console
   $ narsor-cli image build --push registry.example/team   # Kubernetes, or a network server
   $ narsor-cli image build                                # a local Docker-mode server
   ```

3. Replace `controller.local.docker.update_interval` with
   `client.image.check_interval`, if the configuration sets it.
4. Optional: delete the `runtime.yaml` key of `narsor-catalog`.

New tasks start after the publication without another action. No edit of
the runtime bundle and no `kubectl` is needed.

### Running tasks

* A Kubernetes task keeps the image and the runtime bundle that its
  environment pins until the owner refreshes it
  (`narsor-cli task refresh-env`).
* A local Docker-mode task created before the update keeps the image that
  the controller built for its definition, as long as that image exists.
  When the image is gone, the task stops with a problem that says to
  publish an image and refresh the task's environment.

### Rollback

An older version reads the task image and the runtime bundle from
`runtime.yaml` of the catalogue again. Before you roll back, put back
`bundle` and `task_image.built` (on Kubernetes, the `runtime.yaml` key of
`narsor-catalog`). Tasks created or refreshed on the new version pin the
published image: refresh their environment after the rollback.

## Update that removes workflow schema v1

This update removes `schema: v1` and the older state shape of a workflow
file, the workflow key `globals.image` and the repository key `base_image`.
A workflow file or a repository file in an old form does not load. A task
that the new version cannot run does not resume. Nothing is migrated, and
there is no conversion tool: convert the files by hand with the table
below. The full schema is in [the workflow schema](../dev/workflow-schema.md).

### What changes

| Area | Before | After |
|---|---|---|
| Workflow file | `schema: v1` or no `schema` loaded and was converted in memory. A `schema: v2` file in the older shape loaded with a warning. | `schema: v2` is required, in one shape. A removed key is a load error, the same as a misspelled key. |
| Forced jump | In the older shape, only from a state with `allow_manual_override: true`. | From every state that is not terminal. It always needs a reason. |
| Task image | `globals.image`, else the repository `base_image`, else `task_image` of `runtime/runtime.yaml`. | Always `task_image` of `runtime/runtime.yaml`. |
| Repository file | An unknown key was ignored. `base_image` was read. | A key that the file does not know is refused, `base_image` among them. |
| Launch spec | Version 4 for a task of a `v1` or older-shape workflow, version 5 for the others. Both ran. | Only version 5 is written and run. A version 4 task is listed, archived and shows its history, but it does not start or resume. |
| Pinned definition of a local CLI execution | A `definition.yaml` copy with a removed key (for example `prompt`) loaded. | An execution whose pinned copy has a removed key does not resume. The definition snapshot in the launch spec of a server task is not affected. |
| Checkout folder | A converted `v1` workspace was named after the registry id or the last segment of the path. | Always the workspace name of `globals.workspaces`: `workspace/<name>/`. |

### Before the update

1. Finish or cancel the tasks that the new version cannot run:
   * the tasks of a `v1` or older-shape workflow (launch spec version 4);
   * the local CLI executions of a workflow file in an old form, or whose
     pinned `definition.yaml` has a removed key of the table below (for
     example `prompt`, `display` or `globals.image`).

   After the update such a task stops with a message that ends with
   "archive the task and create it again". Archive it, and create it again
   from the converted workflow.
2. Convert each workflow file: in `{catalog}/workflows/`, in
   `~/.config/narsor/workflows/` and in the catalog sets that you publish.
   Use this table:

   | Removed | Write instead |
   |---|---|
   | no `schema` / `schema: v1` | `schema: v2` |
   | `globals.workspace` | `globals.workspaces` with one primary repository |
   | `workspace_access: read-only` | step `workspaces: { root: <primary>, read: [<primary>] }` |
   | `workspace_access: read-write` | step `workspaces: { root: <primary> }` |
   | `choices` list + `transitions` | `choices` map: label → `{ next: <state> }`; `exit` for a linear step |
   | `human` action, `decision` block | step `type: decision` with `by: human` |
   | `inputs` of a `human` action | `variables` |
   | `terminal_states` list | `terminal_states` map with a status |
   | `local.` variable prefix | the name without the prefix, with `scope: local` |
   | `allow_manual_override` | nothing; a forced jump with a reason is always allowed |
   | `prompt` | `message` |
   | `display` | nothing; the fixed task header; `exit.set.workspace.<name>.pr_url` for the PR link |
   | `globals.image`, repository `base_image` | `task_image` in `runtime/runtime.yaml` |

   For example, this step of the older shape:

   ```yaml
   review:
     action:
       type: human
       prompt: Review the plan.
       inputs:
         - { name: comment, type: text }
     choices: [approve, revise]
     transitions:
       approve: implement
       revise: plan
   ```

   becomes:

   ```yaml
   review:
     action:
       type: decision
       by: human
       message: Review the plan.
     variables:
       - { name: comment, type: text }
     choices:
       approve:
         next: implement
       revise:
         next: plan
   ```

3. Remove `base_image` from each repository file,
   `{catalog}/repositories/{id}.yaml`, and from the repository files of the
   catalog sets that you publish. Remove every other key that a repository
   file does not know too: the new version refuses any stray key, not only
   `base_image`.
4. Put the image of your tasks in `task_image` of `runtime/runtime.yaml`
   (see [Task image and digests](../user/catalogue.md#task-image-and-digests)).
   Every task uses this image: a workflow or a repository cannot choose
   another one.

### Update order

1. Convert the catalogue first (steps 2 to 4 above). The new server refuses
   a workflow file or a repository file in an old form. The previous
   release loads the converted files.
2. Update the server, the controller and the runner from one release.
3. Archive each task that stops with "archive the task and create it
   again", and create it again.

### Running tasks

| Task | After the update |
|---|---|
| A task of a `v1` or older-shape workflow (launch spec version 4) | Listed, archived and shows its history. Does not start or resume: the server does not resume it automatically, and it offers no step or exit to choose. |
| A server task of a `schema: v2` workflow (launch spec version 5) | Runs on. Its definition snapshot is read as stored, also when the workflow file had a key that this update removes. |
| A local CLI execution of a workflow file in an old form, or whose pinned `definition.yaml` has a removed key | Does not resume. |
| A task that was created before the update and has not started | Gets the `task_image` of `runtime/runtime.yaml` at its first start, also when the earlier server chose `globals.image` or `base_image` for it. |
| A task with a pinned environment | Keeps its pinned image. |

### Rollback

The previous release reads the converted `schema: v2` files and the
version 5 launch specs. Roll back the server, the controller and the runner
together. The converted files stay valid: you do not need to convert them
back.

A task created by the new version does not run correctly in the previous
release. The new version does not write the `shape` key in the definition
snapshot of a task. The previous release reads a snapshot without this key
as the older shape, so it refuses a forced jump in such a task. After a
rollback, archive each task that was created after the update, and create
it again.

## Update to shared catalog sets

An instance can now use [catalog sets](../user/catalogue.md#catalog-sets)
from git. Without `{catalog}/catalog-sets.yaml`, nothing changes. Nothing is
migrated: the update adds the folder `{catalog}/sets/` and the status
folder `{state}/narsor-server/catalog-sets/` when the first set is fetched.

Set items have names with `/` (`team/ci-green`). So the id of an automation
run can hold `/`, and the clients percent-encode it in a path (`%2F`). A
proxy in front of the server must pass `%2F` unchanged. The Narsor gateway
passes `%2F` inside a path segment unchanged. It refuses (`400`) a segment
in which `%2F` leaves an empty, `.` or `..` part (`a%2F..`, `%2Fetc`,
`a%2F%2Fb`).

### Update order

1. Update the server.
2. Update the gateway (`narsor-admin upgrade --all`, or Helm), if the
   instances are behind one. An earlier gateway refuses a path with `%2F`.
3. Update the observer worker. An earlier worker does not percent-encode
   a run id that holds `/`.
4. Update `narsor-cli`, `narsor` and `narsor-web`. An earlier client lists
   the set items, but has no `catalog-set` commands and no *Catalog sets*
   page.
5. Register the sets. On Kubernetes, add the key `catalog-sets.yaml` to
   `narsor-catalog` and the fetch tokens to `narsor-observer-secrets`, then
   restart the server Pod.

### Rollback

Before you roll back, finish or archive the tasks that use a set workflow,
and remove `catalog-sets.yaml`. An earlier version does not know qualified
names. It ignores the folder `{catalog}/sets/`.

## Update to one-step onboarding and owner values

`narsor-cli auth login`, the TUI and the browser interface now take the
claim code in the sign-in step. `narsor-admin instance add --owner <value>`
gives an instance to an owner value without a claim code (see
[The owner](server.md#the-owner)). Without `--owner` and without the new
server settings, the servers behave as before, and the update needs no
special order. The order below is for platforms that use owner values.

The new fields of the protocol are additive: `owner_rule` in the answer of
`GET /auth/v1/whoami`, in `GET /internal/v1/bootstrap-status` and in
`GET /internal/v1/sleep-status`. A server leaves them out when the
instance has no owner rule. Earlier clients, an earlier `narsor-admin` and
an earlier gateway ignore them. An earlier `narsor-cli` has no claim step
in `auth login`: its users run `narsor-cli auth claim <code>`, which still
works.

### Update order

1. Update every copy of `narsor-admin`. An earlier `narsor-admin` refuses
   an `admin.yaml` that has `owner`, and does not know `--owner`.
2. Update the gateway (`narsor-admin upgrade --all`, or Helm) **before**
   you add an instance with `owner.match: every_request`. An earlier
   gateway does not know the rule of such an instance: it lets every valid
   token of the issuer wake the instance. The server still refuses every
   token that does not match.
3. Update the instances (`narsor-admin upgrade --all`). `upgrade` keeps the
   owner settings of each instance; an instance installed earlier has no
   owner value and keeps its claim code path.
4. Update `narsor-cli`, `narsor` and `narsor-web` of the users, so that
   they can claim an instance in the sign-in step.

### Rollback

An instance with an owner value has `server.owner_claim`,
`server.owner_value` and `server.owner_match` in its configuration. An
earlier server refuses these keys and does not start. Do not roll back such
an instance; remove it and add it again with an earlier `narsor-admin`
without `--owner`. Instances without an owner value can roll back.

## Update to acceptances with a state and the probe Pod

`narsor-admin` now records whether you accepted a hardening outcome as
`not delivered` or as `unverified`. An acceptance as `unverified` does not
cover an outcome that is `not delivered`. `narsor-admin` can also check the
cluster contract from a probe Pod when the cluster refuses impersonation.

**`narsor-admin doctor` can fail after the update** for an outcome that is
`not delivered` and that you accepted earlier. An earlier acceptance has no
state and counts as `unverified`. This always applies to
`task-egress-limited` when you accepted it because the namespace has no
egress NetworkPolicy.

### Update order

1. Update every copy of `narsor-admin`. The servers and the controllers need
   no update. An earlier `narsor-admin` refuses an `admin.yaml` that has
   `allow_probe_pod`, and reads the new acceptances as none.
2. Behind Rancher, or on another cluster that refuses impersonation, set
   `allow_probe_pod: true` in `admin.yaml`. See
   [When the cluster refuses impersonation](cluster-contract.md#when-the-cluster-refuses-impersonation).
3. Run `narsor-admin doctor <user>` for each instance.
4. Fix each outcome that is `not delivered`. If you accept it, run this
   command while the instance is awake, with all outcomes that you accept:

   ```bash
   narsor-admin instance add <user> --subject <kind:name> --accept <outcome>
   ```

A script that reads `narsor-admin instance list` finds the state after each
outcome in the column ACCEPTED, for example
`no-host-path:unverified`.

### Rollback

Remove `allow_probe_pod` from `admin.yaml`. An earlier `narsor-admin` ignores
the acceptances that this version recorded: accept the outcomes again with
it.

## Update to quotas without a LimitRange

An instance can now start in a namespace that has a quota on CPU and memory
and no LimitRange. The update needs no special order.

- The init container `catalog` of the server has CPU and memory values. If
  you changed the chart for this, remove your change and use
  `server.catalogInit.resources`.
- If your site profile is a copy of `rancher-kyverno`, add the CPU limits of
  the server and the controller to its `values`. See
  [A quota without a LimitRange](cluster-contract.md#a-quota-without-a-limitrange).
- `narsor-admin doctor` can report `quota-fits-task` as `not delivered` for
  an instance that it reported as `delivered` before. It now finds missing
  values and counts the defaults of a LimitRange.
- `narsor-admin instance add` applies a changed `admin.yaml` when you run it
  again for an instance that has not started yet.

## Update to the login through the gateway

The gateway can sign users in as a confidential client of the identity provider.
The login is off until you set `login.host` in the gateway chart. Without it,
nothing changes and the update needs no special order.

### Update order

1. Update `narsor-cli`, `narsor` and `narsor-web` of every user. An earlier
   version does not know the new login, and the provider refuses its attempt.
2. Update the gateway (`narsor-admin upgrade --all`, or Helm).
3. Set the `login` values of the gateway chart. See
   [Login through the gateway](oidc-login.md#4-login-through-the-gateway-confidential-client).
4. Users run `narsor-cli auth login` again. Their earlier logins and tokens work
   until they expire.

### Rollback

Remove `login.host`. Users then need a token from another source, as before. Do
not give the name of the former login host to an instance.

## Update to the headers of archived tasks

This update makes the History open quickly on a busy server. The server keeps
a header of each archived task, ready to list, and reads no full task record
for the list. The headers replace the archive index. The first start of the
server converts the stored data.

### What changes

| Area | Before | After |
|---|---|---|
| List of archived tasks | Reads the full record of each archived task. | Reads the headers in `orchestration/archive/headers/YYYY-MM.jsonl`, one file for each month (UTC) of archiving. A task without a current header is read from its record. |
| Archive index | `orchestration/archive/index.jsonl` and `index.lock`. | Removed. The folders in `orchestration/archive/tasks/` say which archived tasks exist. |
| Archived task that cannot be read | Can make the list fail. | Left out of the list. The server logs a warning. |
| Event stream of all tasks | After a reconnect, also sends the last event of a task archived meanwhile. | After a reconnect, sends events of active tasks only. A connected client still gets the `Archived` event at once. The stream of one task (`?task_id=`) does not change. |
| Queue number of a new task | Above the numbers of all tasks. | Above the numbers of the active tasks. It can repeat the number of an archived task. |

### Before the update

Back up `{state}/narsor-server/orchestration`. You need the backup to go back
to an earlier release.

### The conversion

The first start of the server converts the store before the API serves. You do
nothing.

- The server writes a header for each archived task and logs `wrote the header
  of an archived task` for each one.
- The server then deletes `index.jsonl` and `index.lock`.
- If a header cannot be written, the server logs a warning and keeps the two
  files. The next start tries again. Until then the task is listed from its
  record.
- If another file of an archived task is damaged, for example
  `runner-session.json`, the server cannot make the header or list the task
  from its record. The task is left out of the list with a warning. The two
  files stay until you repair the file and start the server again.
- An archived record that this server cannot read gets no header, and its task
  is left out of the list. It does not keep the two files. The task is listed
  again only after you repair the record and restart the server.

### Rollback

The task records do not change, but a server of the earlier release finds no
archive index. Its History shows only the tasks that it archives or changes
itself, and it can give a new task the queue number of an archived task. To
roll back, stop the server and replace the whole
`{state}/narsor-server/orchestration` folder with the backup. Do not copy the
backup over the folder: headers of later data would stay.

If a server of the earlier release ran on the converted data without the
backup, you can update again with no manual step. That server writes a new
`index.jsonl` when it changes an archived task. The next start finds the file,
compares each header with its record, and writes the headers that differ.

If you put back archived tasks from a backup and keep the current
`orchestration/archive/headers/`, delete that folder before the start. The
server does not look for such a change when there is no `index.jsonl`, and a
header of later data stays in use. The start then writes all headers again.

## Update that removes workflow paths from the API

This update stops every server from opening a workflow file at a path that a
client sends (CodeQL `rust/path-injection`). A task always runs a workflow of
the server's catalogue, by its name. Stored tasks and data need no
migration.

### What changes

| Area | Before | After |
|---|---|---|
| `POST /control/v1/workflows/validate` | `{ "path": … }`, a file on the server's disk; local daemon only. | `{ "source": "<YAML text>" }` on every server. A body with `path` is refused (`422`). |
| `POST /tasks` | `workflow`: a catalogue name, or a file path on the local daemon. | `workflow`: a catalogue name only. A path is `400 invalid_workflow`. |
| `GET /control/v1/capabilities` | `workflow_paths`, `workflow_paths_reason`. | Removed. |
| `narsor-cli` | `run <file>`, `task create --file`; `validate <file>` sent the path. | `run` and `task create` take a name; `validate <file>` and `task validate <file>` read the file and send its text. |
| TUI and web new-task form | A *path…* entry. | Removed: only catalogue workflows. |

### What you do

Put each workflow file that you ran by its path into a workflow directory
of the catalogue (`{catalog}/workflows/` or `~/.config/narsor/workflows/`)
and run it by its name.

### Update order

Update the server and the clients (`narsor`, `narsor-cli`, `narsor-web`)
together. An older client cannot validate a file on a new server, and an
older client that expects `workflow_paths` cannot read the capabilities of
a new server.

## Update to the Kubernetes cluster contract

This update makes Narsor ship only its own namespaced Kubernetes objects.
What a cluster adds around an instance namespace (admission rules, task
storage, quotas, egress control) is now the cluster's, as the
[cluster contract](cluster-contract.md) describes. The controller no
longer checks images and Secrets against allowlists, and the server takes
the queue of a watched gate from the task's pinned workflow definition.
Stored tasks need no migration: their launch specs still load and verify.

### What changes

| Area | Before | After |
|---|---|---|
| Helm charts | `narsor-platform` (admission policies, task StorageClass, StorageClass read right) and `narsor-instance`. | Only `narsor-instance`. It no longer creates the Namespace, Pod Security labels, the admission parameters `narsor-admission`, the ResourceQuota, the LimitRange or the task egress NetworkPolicy. |
| `deploy/kubernetes/` | Admission policies, the labelled Namespace and a ClusterRole. | Only namespaced objects. |
| `backend.yaml` | `allowed_registries`, `allowed_secrets`, `harness_home`, `claude_profile_files`. | Removed. The controller refuses to start while the file names one of them, and names the key. |
| Controller | Checked the task StorageClass's reclaim policy and re-checked each Pod against a copy of the admission rules. | Reads no StorageClass; launch validation is structural only. |
| HOME on Kubernetes | `harness_home.mode`: `private` or `host`. | Always the private HOME on the task PVC. |
| Claude profile | Mapped keys to paths with `claude_profile_files`. | The Secret is mounted whole as Claude's configuration directory; each key is a file name. |
| `narsor-cli harness-profile edit` | Read the controller's ConfigMap (`--config-map`, `--backend-config`). | Takes `--secret <name>` and `--namespace <ns>` directly. |
| Workflows | A state could set its own `image`; `globals.image` could be `{ reference, digest_policy: resolve }`. | A state's `image` is a validation error; an image is always a reference pinned by digest, and the `digest_policy` form no longer loads. |
| Watched gates | The runner reported the queue, choices and variables. | The runner reports the step and the rendered params; the server takes the rest from the pinned definition. |
| `narsor-admin` | Created the labelled Namespace and `narsor-admission`; `admin.yaml` had `network_policies_enforced`. | Applies your site profile (`namespace`, `task_storage_class`, `manifests` in `admin.yaml`) and checks the cluster contract with `doctor`. `network_policies_enforced` is refused. |

### Before the update

1. **Remove the four settings from `backend.yaml`.** The ConfigMap
   `narsor-controller-config` is seeded once and then belongs to the user,
   so the upgrade does not change it. Delete `allowed_registries`,
   `allowed_secrets`, `harness_home` and `claude_profile_files`. Without
   this the new controller refuses to start and names the key.
2. **Rename the Claude profile keys.** When the profile Secret used
   `claude_profile_files` to map keys to other paths, rename each key to the
   name of its file in Claude's configuration directory (for example
   `settings` → `settings.json`). Files in subdirectories (skills, agents,
   commands) cannot be part of the profile any more.
3. **Provide the cluster contract.** The `narsor-platform` chart is gone.
   A platform administrator must deliver equivalent policies as the
   [cluster contract](cluster-contract.md) describes: a task StorageClass
   with `reclaimPolicy: Delete`, admission rules for task Pods and for the
   controller's deletes, and, where you want them, a quota and a task
   egress NetworkPolicy (see the
   [example site profiles](../../deploy/site-profiles/README.md)). The
   update does not delete the cluster-scoped objects of the old platform
   chart: the admission policies and their bindings, the StorageClass and
   the ClusterRole `narsor-controller-storageclasses` stay until you
   remove or replace them, and so do the namespace labels. The first
   upgrade of an instance with the new chart deletes the namespaced
   objects the old instance chart rendered: `narsor-admission`, the
   ResourceQuota, the LimitRange and `narsor-task-egress`. The old
   admission bindings deny the Pods and PVCs of a namespace labelled
   `narsor.dev/admission: enforce` that has no `narsor-admission`
   (`parameterNotFoundAction: Deny`), so remove those bindings, or that
   namespace label, before you upgrade the instances.
4. **Fix the workflows.** A workflow whose state sets its own `image`, or
   whose `globals.image` uses `digest_policy: resolve`, no longer loads.
   Move the image to `globals.image` and pin it by digest
   (`<name>@sha256:<digest>`).

### Update order

1. Update the control plane (`narsor-server`).
2. Update the controllers, with `backend.yaml` already cleaned.
3. Update the clients (`narsor-cli`) together with the server.

### Existing instances

`narsor-admin upgrade` changes only the chart: it does not apply the site
profile's manifests or namespace labels, and it does not check the cluster
contract. For the instances you already run:

1. **Write the site profile into `admin.yaml`.** Delete
   `network_policies_enforced`: `narsor-admin` refuses a file that names
   it. Add the keys of a site profile (see
   [Site profile keys](narsor-admin.md#site-profile-keys)):
   - `namespace.mode: create` for the namespaces `narsor-admin` created. A
     registry entry without a namespace mode is read as `create`.
     `namespace.labels`: the label your new admission bindings select.
   - `task_storage_class`: the task StorageClass. The chart's default,
     `narsor-delete`, is the class the old platform chart made.
   - `manifests`: a directory with the quota, the LimitRange and the task
     egress NetworkPolicy you want in each namespace. Copy them from the
     [example site profiles](../../deploy/site-profiles/README.md).
2. **Apply the profile to each instance namespace before you upgrade it.**
   Run `kubectl apply -n NAMESPACE -f MANIFESTS_DIR`, and
   `kubectl label namespace NAMESPACE KEY=VALUE` for each label of
   `namespace.labels`. Replace `NAMESPACE` with the instance namespace
   (`narsor-admin instance list` shows it) and `MANIFESTS_DIR` with your
   `manifests` directory. The upgrade deletes the chart's old
   `narsor-task-egress`; the profile's `narsor-site-task-egress` has a
   different name, so applying it first leaves no window in which running
   tasks have no egress policy.
3. **Upgrade the instances**, as
   [Administering Narsor on Kubernetes](narsor-admin.md#narsor-admin-upgrade---all--user---images-filetag)
   describes.
4. **Run `narsor-admin doctor <user>`** for each instance. It checks the
   backend configuration and every outcome of the
   [cluster contract](cluster-contract.md). The registry of an existing
   instance accepts no outcome, so every outcome that is not delivered is
   reported.
5. **Fix or accept each reported outcome.** Fix an outcome needed to
   function (`task-storage-deletes`, `quota-fits-task`) on the cluster or
   in the profile. For a hardening outcome, fix it or accept it:
   `narsor-admin instance add <user> --subject <kind:name> --accept <outcome>`.
   The release is already installed, so `add` does not change the chart;
   it checks the outcomes again and records the acceptance in the
   registry. Run it while the instance is awake. Then run `doctor` again:
   it exits with 0 when every outcome is delivered or accepted.

### Running tasks

* **Kubernetes tasks keep their pinned runner.** A Kubernetes task runs the
  runner of the runtime bundle pinned in its launch spec until its owner
  refreshes its environment (`narsor-cli task refresh-env`). Such an older
  runner still reports the queue, choices and variables of a watched gate;
  the server ignores those fields.
* **Observer episodes need a pinned definition.** The server starts an
  observer episode only for a step that the task's pinned definition
  declares as a `decision` gate with `watch`. A task without a readable
  pinned definition no longer starts observer episodes. A gate stored
  before the update takes its queue from the definition, and its entry
  moves to the declared queue.

### Rollback

An older controller reads the removed settings and the task StorageClass,
the latter through the cluster-scoped read right of the old platform
chart. Restore both before you start an older controller.

## Update to the task outcome and *Clone*

This update records how each task ended (its outcome) and adds the action
*Clone*, which fills a new-task form from any task, archived too. The stored
data needs no migration: a task record without an outcome loads as before,
and tasks archived before the update show the outcome *unknown*.

### What changes

| Area | Before | After |
|---|---|---|
| Task record | No outcome. | `outcome`: set when the run reaches a terminal state of its workflow (the latest end wins), frozen at archive; a task archived without one gets *stopped*, *error* or *unfinished* there. |
| Archived task list | Usage and end of the run. | Also the outcome (`archived_run.outcome`). |
| Actions | — | *Clone* on every task (send kind `clone`). |
| Control API | — | `GET /control/v1/tasks/{task_id}/clone-draft`: the filled new task, or a refusal (`400`, `unknown_workflow` or `invalid_workflow`). |
| Web *History* | A list; an archived task opens in a dialog. | A table with search and sorting, and a details panel (`#/history/<id>`). |

### Update order

1. Update the control plane (`narsor-server`).
2. Update the clients (`narsor`, `narsor-web`). An older client shows no
   outcome and reads *Clone* as an action it does not know; it cannot send
   it. `narsor-cli` lists *Clone* among the actions and has no command for
   it.

Controllers and runners do not change.

### Rollback

An older server ignores the `outcome` of a task record; the records load and
work as before.

## Update that removes the version migrations

This update removes the one-time conversions of older installations. The
installer no longer has the "Data migration" and "Runtime catalogue" steps,
and the release no longer ships `narsor-migrate`. The last release with
them is v0.53.0.

### What changes

| Area | Before | After |
|---|---|---|
| `narsor-migrate` | Shipped with the `local` and `server` roles; the installer ran it | Not shipped; the installer removes an old copy from the binary directory |
| Installer option `--migrate` | Let a non-interactive installation run the data migration | Removed: the installer passes it to `narsor-cli init`, which refuses it |
| Old layout (D82) | `narsor-server` refused to start until the data was moved | Not checked: the server starts as a new, empty installation beside the old files |
| Old runtime catalogue `{catalog}/runtime.yaml` | Read, with a warning, while `{catalog}/runtime/runtime.yaml` did not exist | Not read: the catalogue has no runtime catalogue until you move the file |
| `{old state}/observers/` | The server warned at start that the records are ignored | No warning |

### Before the update

An installation that was first installed with v0.34.0 or later, and whose
installer did all its steps, needs nothing. For all other installations,
make sure that no older data is left:

1. Update to v0.53.0 with the installer of v0.53.0:

   ```bash
   curl -fsSL https://github.com/glakartur/narsor/releases/download/v0.53.0/install.sh | bash
   ```

   Do not use the installer of a newer release for this step: it refuses
   the v0.53.0 archive, because that archive holds `narsor-migrate`.
2. Let the installer do the "Data migration" and the "Runtime catalogue"
   steps (see [Update to a directory per program](#update-to-a-directory-per-program-state-ownership)
   and [Update to the runtime directory](#update-to-the-runtime-directory)).
   Make sure that the two steps print:

   ```text
   No data of an older version to migrate.
   No old runtime catalogue to move.
   ```

   If you are not sure, run the installer of v0.53.0 again, or run its
   checks by hand. They change nothing:

   ```bash
   narsor-migrate --dry-run          # prints "Nothing to migrate."
   narsor-migrate runtime-catalog    # prints "No runtime catalogue at the old place …"
   ```

3. Then update to this version.

### Rollback

Install v0.53.0 again. This update changes no stored data.

## Update to English client texts

This update changes the language of the texts that narsor writes. The TUI and
the web UI are now in English. Their labels, menus, help, notices and
errors are English.

### What changes

- The TUI and the web UI show English labels. For example, the views are
  *Tasks*, *History*, *Automations* and *Repositories*. The task tabs are
  *Conversation*, *Progress*, *Events*, *Conductor*, *State* and *Info*.
- The CLI prints English texts.
- The server writes English texts for the actions it offers and for the
  reasons it gives when it refuses a request. The runner writes English
  texts too. This holds for records that are created after the update.
- No setting brings back Polish.
- Texts that people or agents wrote are shown as they were stored. The
  update does not translate them.
- Records that were stored before the update keep their Polish texts. The
  clients show them as stored.
- The fixed field names of the answer panel keep their values on the wire.
  A client shows the English label. The wire value does not change.

### What you do

1. Update the server, the runners and the clients in your usual order. No
   special order is needed.
2. Tell the users that the interface is now English.
3. If a script or a document of yours quotes a Polish label or message of
   narsor, change it to the English text.

## Update to the task store: history files and the archive folder

This update keeps the owner task list, the task commands and the periodic
scans from paying for the history of each task and for the archived tasks.
The owner API, the runner API and the clients do not change. The stored data
changes, and the first start of the server converts it.

### What changes

| Area | Before | After |
|---|---|---|
| Task record (`task.json`) | Version 3. It holds the whole timeline of the last runner snapshot: one link per event, up to 8 MiB. | Version 4. It holds no timeline: only the digests of it and the name of its history file. |
| Timeline of a task | In the record. | `steps.json` holds one header row per step. `history-{n}.jsonl` holds the event links and the attempt, execution and session ids of each step. A runner report appends only what is new. |
| Archived task | In `orchestration/tasks/{task}/`, with its full last snapshot. Every scan reads it. | In `orchestration/archive/tasks/{task}/`, with its record, its credentials and its last event. Its history file is deleted. The History view shows the step headers frozen at archive, as before. |
| Archive index (replaced, see [Update to the headers of archived tasks](#update-to-the-headers-of-archived-tasks)) | None. | `orchestration/archive/index.jsonl`: one line per archived task (task, owner, backend, queue number, position key, revision, archive time). The task list and the event stream take what they need of archived tasks from it. |
| Slow owner request | Nothing in the server log. | A warning `control plane: slow owner request` for each owner request of 400 ms or more (half the owner client limit). |

The warning has these fields: `kind` (the route), `task` (`none` for a
route without a task), `total_ms`, `read_ms` (reading files), `lock_wait_ms`
(waiting for task locks and other file locks), `other_ms` (the rest),
`files_read`, `bytes_read`, `bytes_written` and `cancelled`. When the
client gave up before the answer (`cancelled=true`), for example at the
800 ms limit of the owner client, the warning comes when the work of the
request ends. Then `client_left_ms` tells when the client left, and
`total_ms` is the time until the work ended. The event stream
(`/control/v1/events/stream`) stays open by design and gets no warning.

### The conversion

The first start of the server converts the store before the API serves:

- Each version 3 record moves its timeline into `steps.json` and the history
  file and is saved as version 4. The server logs `converted a task record to
  the current version` for each task.
- Each archived task gets no history file and moves into the archive folder,
  with its line in the archive index. The server logs `moved an archived task
  into the archive folder` for each task. Its event links, attempt ids and
  session ids are deleted. No view showed them.
- An archived record that this server cannot read moves into the archive
  folder as it is, with no line in the index. It no longer shows in the
  History, as before.
- A conversion that fails leaves the record readable as version 3 and logs a
  warning. The next start tries again. A write to such a task converts it
  first.

A large task needs about twice the size of its record on disk for a moment,
because the new files are written before the record shrinks.

### Rollback

There is no rollback by downgrade. A server of the earlier release refuses a
version 4 record (`UnsupportedRecordVersion`), so its task list fails, and it
does not see the archive folder. Back up the state directory before the
update if you may have to go back, and restore that backup to roll back.

## Update to the runner report contract

This update keeps runner traffic from stalling the control plane. It also
writes down the rules of the runner requests in the
[runner report contract](../dev/runner-report-contract.md). The change is
additive: no request or answer of `/runner/v1` loses a field. One stored thing
changes: the server deletes old events from the event log of archived tasks
(see the table and "Rollback").

### What changes

| Area | Before | After |
|---|---|---|
| Runner requests on the server | Some ran on the async workers and could hold them while a task lock was busy. | All run on the blocking pool. A step has a limit of 5 s. At most 128 run at once, and 4 for one task. |
| A runner request that the server cannot serve | A store failure gave `401`. The runner then asked for a renewal. | `503` with `Retry-After` (5 s) and the code `store_unavailable`, `overloaded` or `slow_store`. A `401` is only for a credential that is refused or expired. |
| Heartbeat of an idle runner | Every 30 s: a task record write and a `RunnerReported` line in the task history. | Absorbed: no history line, no record write, no wake-up. The last contact of the runner is still recorded. |
| Largest snapshot | 2 MiB (the default limit of the web framework). | 8 MiB. A larger one gets `413`. The server and the runner log the reason. |
| Retries of a runner | Exponential, with no jitter. | Equal jitter. A `Retry-After` is a lower limit. |
| Runner line in the CLI, the TUI and the web UI | "Observed N ago", from the last snapshot. | "Last contact N ago". |
| Task history of an idle task | A `RunnerReported` line every 30 s. | A line only when a snapshot changes something. |
| Event log of an archived task | All events stay. | When the task becomes `Archived`, the server deletes all events except the last one. At the next start it does the same for each task archived earlier. The deletion cannot be undone. |

### Update order

Update the server first, then the runners, then the clients.

- A runner of the earlier release gets the new `503` from the new server. It
  reads it as a failed request and backs off. It ignores `Retry-After`. Its
  task goes on.
- A runner of this release talks to a server of the earlier release. It gets
  no `Retry-After` and uses the jittered wait. It reads the `413` of the
  earlier limit of 2 MiB as `snapshot_too_large` and logs it.
- The server absorbs the heartbeats of runners of any release. The history of
  an idle task shows fewer `RunnerReported` lines at once, after the server
  update.
- The first start of the new server deletes the old events of all archived
  tasks. It logs one line for each task. Back up the state directory first if
  you need these events. The timeline of an archived task is not in this log:
  it stays in the task record. (The later
  [update to the task store](#update-to-the-task-store-history-files-and-the-archive-folder)
  keeps only its step headers.)
- A CLI, a TUI or a web UI of the earlier release still shows the age of the
  last snapshot. On an idle live task this age grows, although the runner is
  live. Update the clients soon after the server.

### Rollback

A server of the earlier release refuses a snapshot over 2 MiB again. A task
whose snapshot grew past 2 MiB freezes at the rollback. The control plane
applies no snapshot of it, and it keeps its slot. It stays frozen until the
server is updated again. The section "A task whose snapshot goes over the
limit" of the
[runner report contract](../dev/runner-report-contract.md#a-task-whose-snapshot-goes-over-the-limit)
states what an operator can do meanwhile.

A server of the earlier release reads the event log of an archived task as
corrupt, because the log no longer starts at sequence 1. The event reads of
these tasks fail. The event stream of each owner who has such a task
(`/control/v1/events/stream` without a task filter, as the CLI, the TUI and
the web UI use it) cannot open and delivers no events. The earlier server
replays every task of the owner and stops at the first log error. This lasts
until the server is updated again or the state directory is restored from the
backup.

The earlier server also answers a store failure with `401` again, writes
the record for every heartbeat again, and has no admission limit. The task
history of an idle task gets a `RunnerReported` line every 30 s again.

## Update to the usage-limit wait

This update lets a task wait for an exhausted harness usage limit and go on
in the same agent session after the reset (D88). Before, the stop was a
failed attempt: the retry policy started new sessions that failed at once,
and the task ended in `Error`.

### What changes

| Area | Before | After |
|---|---|---|
| A `claude-code` run that stops on the usage limit | A failed attempt; retries in new sessions, then `Failed`. | The execution is `Paused`; no failed attempt. The same session goes on after the reset. |
| Task state | `Error` after the retries. | `Paused` with the reason "usage limit of <harness> — resumes at HH:MM"; the slot is free. |
| Runner snapshot | — | A new optional field `usage_wait` (harness, reset time). |
| Task record | — | A new optional field `usage_wait` with `resume_at`. Old records read as "no wait". |
| Task history | — | `UsageWaitScheduled`, `UsageWaitResumed`; slot release with the reason `usage_limit`. |
| Reserved idempotency keys | `slot-release:`, `auto-resume:` | Also `usage-resume:`. An owner command with this prefix is refused. |
| Backend `limits` | — | `usage_wait_retry_secs` (default 900) and `usage_wait_margin_secs` (default 60). |

### Update order

Update the server first, then the runners, then the clients. A new runner
that sends `usage_wait` to an older server is ignored by it: the task shows
`Running` with a parked execution and nobody resumes it. An older client
shows a waiting task as a plain `Paused`.

### Rollback

An older server ignores the new fields of the task record. A task that waits
at the rollback stays `Stopped`; resume it by hand.

## Update to scripts that create tasks as the CLI does

This update removes `tasks` from the queue file. A `check` script creates a
task with `narsor-cli task create` and the same arguments as from the
console: the workflow, `--input`, `--repository`, `--branch`, `--ticket`,
`--title`, or all of them as one JSON object with `--stdin`.

### What changes

| Area | Before | After |
|---|---|---|
| Queue file | `tasks`: workflow, workspaces, backend, profile, `mapping`, `task_limit_per_run`, `import_backlog` | No `tasks`. A queue file with it is a problem and does not run. |
| `narsor-cli task create` in a script | Only `--data` with the mapped fields | The options of the console (`WORKFLOW`, `--input`, …), and `--stdin`. `--data` is removed. |
| `narsor-cli task decide` | `--data JSON` or the options | `--stdin` (the same JSON) with the options over it. `--data` is removed. |
| Task limit per run | `tasks.task_limit_per_run`; over it the pair stopped in `needs_attention` | None: the script decides how many tasks it creates. A stored `needs_attention` pair is `active` again. |
| Script input | `import_backlog` | Removed: put it into `condition` when a script needs it. |

### Before the update

For each queue file with `tasks`: remove `tasks`, and change the
`narsor-cli task create` line of its script to name the workflow and to
give the inputs, repositories, ticket and title. Do this together with the
update of the server: the old server refuses `task create` without
`--data`, the new one refuses a queue file with `tasks`.

## Update to the runtime directory

> The installer and `narsor-migrate` that this section names are in v0.53.0
> and earlier releases. Later releases do not move the files and do not read
> the old place; see
> [Update that removes the version migrations](#update-that-removes-the-version-migrations).

This update moves the runtime catalogue and the component scripts it names
into one directory of the catalogue, `{catalog}/runtime/`:

```text
{catalog}/runtime.yaml   ->  {catalog}/runtime/runtime.yaml
{catalog}/components/    ->  {catalog}/runtime/components/
```

A bare-string script path in `runtime.yaml` (`install`, `version`) is now
relative to the directory of `runtime.yaml`, and must stay inside that
directory. With the file at the catalogue root, that is the same rule as
before, so the usual `components/...` entries do not change. A sealed task
image holds the script text, not the path. So when you move the files
without changing the text, every task keeps its environment identity, and
`narsor-cli task refresh-env` reports no change.

### What changes

| Area | Before | After |
|---|---|---|
| Runtime catalogue | `{catalog}/runtime.yaml` | `{catalog}/runtime/runtime.yaml` (`.yml` also accepted) |
| Component scripts | `{catalog}/components/` | `{catalog}/runtime/components/` |
| Script paths | Relative to the catalogue root | Relative to the directory of `runtime.yaml` |
| Example catalogue | `examples/catalog/runtime.yaml`, `examples/catalog/components/` | `examples/catalog/runtime/` |

### The transition

Until the files move, the server reads `{catalog}/runtime.yaml` at the old
place. It resolves the scripts from the catalogue root and logs one warning
per process with the move to make. A write of the runtime catalogue through
the API goes to the file in use.

When both `{catalog}/runtime.yaml` and `{catalog}/runtime/runtime.yaml`
exist, neither file wins. Task creation and environment refresh fail with an
error that names both files. Keep one of the two, and delete the other.

A later release removes the old place. Its update notes will say so.

### The installer moves the files

For the `local` and `server` roles, the installer moves the files after the
data migration. First it runs `narsor-migrate runtime-catalog`, which only
plans: it reads the same configuration as `narsor-server` (`--config-file`
or `--config`, else the one the server finds), checks for a running
program and for a collision, and prints the moves. Then bash does each move
with `mv -n`: `components/` first, then `runtime.yaml`. Right before each
move, the installer checks again that nothing exists at the target (for
`runtime.yaml`, also `runtime.yml`), and afterwards that the source is gone.
It never copies, deletes or overwrites a file, so it makes no backup and
asks no question. A rerun after a crash between the two moves finishes the
move.

- **Narsor still runs.** An interactive installer offers once more to stop
  it. When you decline, or with `--non-interactive`, the installer skips
  the move, prints in a highlighted line what to do, and continues. Stop
  Narsor, then run the installer again. The same happens when a program
  that the installer did not see holds a lock of the installation.
- **Both layouts exist** (`runtime/runtime.yaml` is already there, or both
  `components/` and `runtime/components/` exist), **or a move fails** (for
  example, the catalogue is read-only, or a file appears at the target
  after the check). The installer prints both paths or the failed move.
  It overwrites nothing. A non-interactive installation then
  fails; an interactive one continues.

### Scripts outside `components/`

A bare-string script outside `components/` (for example
`install: tools/x.sh`) moves with the rest. The installer prints a warning
that names the entry, after the move. After the move, that script is looked up in
`{catalog}/runtime/`, where it is not. A Docker-mode task does not start
until you move the script into `{catalog}/runtime/` (here
`{catalog}/runtime/tools/x.sh`) or make it inline (`{ inline: "…" }`).

### Run it by hand

Run the installer again after you stop Narsor. Or move the files
yourself with a no-clobber `mv`. Stop Narsor first:

```console
$ narsor-migrate runtime-catalog              # print the plan; changes nothing
$ mkdir -p {catalog}/runtime
$ mv -nT {catalog}/components {catalog}/runtime/components   # when it exists
$ mv -nT {catalog}/runtime.yaml {catalog}/runtime/runtime.yaml
```

`mv -n` does not fail when it skips a file, so check that the old path is gone.
Pass `--config FILE` or `--root DIRECTORY` before `runtime-catalog` when the
server uses them. Exit status of `runtime-catalog`: 0 planned, or nothing to
move; 1 the check could not run; 2 usage or configuration error; 3 the
runtime directory already holds what would move; 5 a Narsor program still
runs.

### The catalogue in a ConfigMap

The `runtime.yaml` key of a catalogue ConfigMap now maps to
`runtime/runtime.yaml`.
If you keep your own copy of the init script, change that mapping. Also make
the script delete `{catalog}/runtime.yaml` before the copy, as it already
empties `automations/` and `queues/`. Otherwise, on a catalogue that
persists between Pod starts, the old file stays beside the new one and stops
every task. Until you change the mapping, the old place keeps working.

### Rollback

An older version reads only `{catalog}/runtime.yaml`. Before you go back,
move `{catalog}/runtime/runtime.yaml` to `{catalog}/runtime.yaml` and
`{catalog}/runtime/components/` to `{catalog}/components/`.

## Update to the fixed queue order (D84)

This update keeps every task at its place in its backend's queue until the
owner moves it. Before, a resume on a full backend, and the resume that an
answer, a comment or an operator command causes, put the task at the front
of the queue. Now the task goes back to the queue at its own place.

### What changes

| Area | Before | After |
|---|---|---|
| Stored task record | Version 2, with a dense `rank` (1, 2, 3, …). | Version 3, with a sparse `position_key`. |
| Resume on a full backend | The task goes to the front of the queue. | The task keeps its place in the queue. |
| Position shown by the clients (`#n`) | The stored rank, archived tasks included. | Computed by the server among the tasks that are not archived. An archived task shows `#0`. |

The protocol between the server, the controllers and the clients does not
change, so you can update them in any order.

### The migration

The first time the control plane reads a backend that has records below
version 3, it gives each record of that backend a position key in the
current queue order. The order that the owner set before the update stays.
The migration runs under the backend's schedule lock, is safe to stop, and
continues where it stopped at the next read. It writes nothing when every
record is already at version 3.

In a queue that the owner reordered, the migration can give a run of tasks
consecutive keys. The first move into such a run rewrites the keys of some
tasks in it, one time. Later moves there write only the moved task.

### Rollback

There is no rollback by downgrade: an older server refuses a version 3
record. Back up the state directory before the update if you may have to go
back, and restore that backup to roll back.

## Update to the environment refresh

This update lets the owner refresh the environment of a stopped task
(`narsor-cli task refresh-env <task>`, the action *Refresh environment* in
the TUI and the web): the control plane resolves the environment from the
current catalogue again and stores it in the task's launch spec under a new
generation. The workflow, its version, the inputs, the workspace, the
resources, the title and the ticket do not change. The stored data needs no
migration, and a task that you do not refresh works as before.

### What changes

| Area | Before | After |
|---|---|---|
| Environment of a task | Sealed at creation; a change in the catalogue reaches only new tasks. | Sealed at creation; a refresh seals it again from the current catalogue. |
| Runner on existing task storage | Refuses a launch spec whose digest differs from its storage copy (foreign storage). | Accepts a newer spec of the same task when only the environment differs and the spec verifies; refuses all other differences as before. |
| Docker mode, task without a task image | The refusal says to create the task again. | The refusal names `narsor-cli task refresh-env <task>`. |
| Task history | — | A refresh records an `EnvironmentRefreshed` event with the owner, the old and new environment identity and the difference. |

### Update order

1. Update the control plane (`narsor-server`).
2. Update the controllers and the runners (`narsor-controller`,
   `narsor-runner`). On the local backend the runner sits next to the
   controller, so update both binaries together.
3. Update the clients (`narsor-cli`, `narsor`, `narsor-web`). An older client
   does not offer the refresh and shows the new event as an unknown event.

Refresh a task only after its runner is updated. A runner of an older
version does not know the refresh: it finds a launch spec with a new digest
on task storage that holds the old one and refuses it as foreign storage.
The task then fails to start; it starts again after you update the runner.

### Kubernetes: update the controller first

On Kubernetes the runner of a task comes from the runtime bundle sealed in
the task's environment, not from the controller's machine. A refresh seals
the bundle of the controller at that moment: the `runtime` image of its
Narsor release (see
[Update to the published task image](#update-to-the-published-task-image)).
So refresh a Kubernetes task only after its controller runs the new
release.

**Known risk.** A refresh can give a task a newer runtime bundle than the
one that started its execution. There is no documented compatibility rule
for a newer runner that resumes an older execution, so a resume can fail.
This risk is accepted.

### Rollback

An older runner refuses the storage of a task that you refreshed (foreign
storage), so do not roll back the runners while refreshed tasks must run.
Tasks that you did not refresh are not affected.

## Update to a directory per program (state ownership)

> `narsor-migrate` and the installer step that this section names are in
> v0.53.0 and earlier releases. Later releases do not move the data and do
> not refuse to start on the old layout; see
> [Update that removes the version migrations](#update-that-removes-the-version-migrations).

This update gives every program a directory of its own below the state
root and the work root. The installer of the new version moves an existing
installation there once with `narsor-migrate`, after a backup. The programs
themselves move nothing: the new `narsor-server` refuses to start while the
old layout is not moved. The move is one way.

### What changes

| Area | Before | After |
|---|---|---|
| Built-in `server.state`, `server.work` | `.`: the `global.root` itself, next to the catalogue | `state` and `work` below `global.root` |
| Server files (`auth/`, `orchestration/`, `materials/`, `observer-queues/`, `agent-harness.json`) | `{state}/` | `{state}/narsor-server/` |
| Old log `narsor.log` | `{state}/narsor.log` | `{state}/narsor-server/narsor.log` (kept, nobody writes it) |
| Discovery and autostart files | `{state}/daemon.json`, `daemon.lock`, `daemon.lock.guard` | `{state}/run/` (the old files are deleted) |
| Local controller, credential side (`credential`, `credential.lock`, `secrets/`, `images/`) | `{state}/local-controller/` | `{state}/narsor-controller-local/` |
| Local controller, storage side (`storage/`, `workloads/`, `readers/`) | `{work}/local-controller/` | `{work}/narsor-controller-local/` |
| Per-task records of the local controller (`tasks/`) | `{work}/local-controller/tasks/` | `{state}/narsor-controller-local/tasks/` |
| Web session (`web-session`, `web-open.html`) | `{state}/` | `{state}/narsor-web/` (the old files are deleted, a new session is made) |

An explicit `server.state` or `server.work` (flag, environment or file)
keeps its value: the files move below the same root. With the built-in
values the old files are in `global.root` and move below
`global.root/state` and `global.root/work`. The catalogue does not move.

### The installer runs the migration

For the `local` and `server` roles the installer runs `narsor-migrate`
after it installed the binaries and stopped the running Narsor processes
(see [Install on Linux](../install/linux.md)):

- **Interactive:** `narsor-migrate` prints its plan, runs its checks and
  asks `Back up and migrate now? [y/N]`.
- **`--non-interactive --migrate`:** it migrates without a question
  (`--yes`). A refusal or a failure makes the installation fail.
- **`--non-interactive` without `--migrate`:** the installer prints the plan
  and the command to run; nothing is moved.
- **Narsor still running** (you answered no to stopping it): the installer
  skips the migration with a highlighted message and the command to run.

Until the migration is done, the new `narsor-server` stops at start with a
message that lists the old entries it found and the exact `narsor-migrate`
command. A fresh installation has no old entries and starts normally.

### What `narsor-migrate` does

`narsor-migrate` reads the configuration as `narsor-server` does (`--config
<file>`, `--root <dir>`, the `NARSOR_*` variables and the configuration file
it finds) and works out the old roots from it. One run:

1. **Finds what is left of the old layout.** With nothing there, or with the
   marker `{state}/narsor-server/layout-migrated`, it prints
   `Nothing to migrate.` and exits 0.
2. **Prints the plan:** every entry that moves and its new place, the stale
   files it deletes, the old entries it leaves, what the backup holds, the
   estimated backup size and the free space where it goes.
3. **Checks, before it changes anything,** and refuses (exit 3) when:
   - an old daemon holds `{old state}/daemon.instance.lock`, a new server
     holds `{state}/narsor-server/daemon.instance.lock`, or an old or new
     local controller holds its `credential.lock`;
   - a runner of the old local controller still lives: a process (pid and
     start time in `{old work}/local-controller/workloads/` and `readers/`)
     or a container that `docker` reports as running;
   - a workload record names a container and `docker` cannot answer (no
     `docker`, no daemon, no permission). Check with
     `docker ps --filter label=io.narsor.workload` yourself, remove what
     runs, and run again with `--assume-containers-stopped`;
   - an entry to move is a symbolic link;
   - the backup needs more than the free space on its filesystem (the
     estimate plus 10 %). Choose another place with `--backup-dir`.
4. **Asks for confirmation** on a terminal. Without a terminal it refuses
   (exit 4) unless you pass `--yes`.
5. **Writes the backup** (see below).
6. **Moves the files.** It moves the server's entries by allowlist, splits
   the old `local-controller/` into the controller's state and work
   directories, records the controller's `controller-id` from the old
   directory (so the Docker images it built earlier stay its own), renames
   the Claude Code sessions of the tasks (see below), changes the workspace
   paths in the stored execution of each task to the new storage path (so a
   stopped task resumes in its moved workspace), deletes the stale discovery,
   autostart, instance lock and web session files, and writes the markers
   `{state}/narsor-controller-local/layout-migrated` and, last,
   `{state}/narsor-server/layout-migrated`. It removes the old
   `local-controller/` directories when they are empty.
7. **Prints a summary:** the backup, what moved, what was deleted and what
   is left for you to delete.

Within one filesystem each entry is renamed. Across filesystems it is
copied, compared with the source (entries, bytes, links, modes and
modification times), given its original modes and times again (`0600` files,
`0700` directories), and then the source is deleted. Sockets and FIFOs are
not copied; a warning names each one. A read-only directory of a task (for
example a module cache) is made writable for its owner when the copied
source must be deleted. A failed move stops the run (exit 1) and names the
file; correct the cause and run `narsor-migrate` again. A run after a crash
finishes the move.

`secrets/` and `images/` that a newer `narsor-cli secret set` or
`narsor-cli image refresh` created before the migration are merged: the new
entries stay, the old ones are added, and an old entry with the same name
as a new one stays in the old `local-controller/` directory with a warning.

**Claude Code sessions.** The workspace of every task moves with its
storage, and Claude Code finds a session by its working directory. In
each task's private HOME on storage, the migration renames
`home/.claude/projects/<key of the old path>` to the key of the new path,
so a stopped task resumes its session. Not covered:

- a task that ran with a host HOME (`controller.local.home: host`) or a
  `CLAUDE_CONFIG_DIR` outside its storage: its sessions are in your own
  `~/.claude/projects/` under the old path, and the task cannot resume them;
- a path longer than 200 characters, which Claude Code shortens with a
  hash: a warning names that session and it is left.

A task in the Docker work mode sees its storage at the same path inside
its container, so its sessions are renamed the same way.

### Exit status of `narsor-migrate`

| Status | Meaning |
|---|---|
| 0 | Migrated, nothing to migrate, or a dry run with nothing to refuse |
| 1 | The migration started and stopped; the message names the file. Run it again to finish |
| 2 | Wrong command line or a configuration that does not hold up |
| 3 | Refused before anything changed |
| 4 | Not confirmed; nothing changed |

### The backup

The backup is a zstd-compressed tar archive, written before anything moves:
`<global.root>/backups/layout-migration-<UTC time>.tar.zst` (for example
`~/.narsor/backups/layout-migration-20261122T101500Z.tar.zst`). The
directory is created `0700`, the archive `0600`. `--backup-dir <dir>` puts it
elsewhere; `--no-backup` skips it.

It holds the old-layout entries only, not the whole root: with the built-in
values the old state root is `global.root`, which also holds the catalogue
and the new directories. These entries go in, from the old state root:
`auth/`, `orchestration/`, `materials/`, `observer-queues/`,
`agent-harness.json`, `narsor.log`, `local-controller/`, the daemon files
(`daemon.json`, `daemon.lock`, `daemon.lock.guard`, `daemon.instance.lock`),
the web session files, and the old `executions/`, `launch-specs/` and
`observers/`; from the old work root (when it is another directory) its
`local-controller/`. Modes, times and symbolic links (as links) are kept;
sockets and FIFOs are left out. Each entry is stored under its absolute path
without the leading `/`. After writing, the archive is read back and its
entries counted.

`narsor-cli purge` and `install.sh --uninstall --purge` delete the data
directory with its `backups/`. Copy a backup elsewhere if you want to keep
it.

### Restore the backup

1. Stop every Narsor process (`narsor-server stop`).
2. Remove what the migration made: `{state}/narsor-server/`,
   `{state}/narsor-controller-local/` and `{work}/narsor-controller-local/`
   (with the built-in values: `~/.narsor/state/narsor-server/` and so on).
   Anything the new version wrote there is lost.
3. Extract the archive at `/`; it puts every entry back at its old path:

   ```bash
   tar --zstd -xpf ~/.narsor/backups/layout-migration-20261122T101500Z.tar.zst -C /
   ```

   Without `tar --zstd` (GNU tar older than 1.31):
   `zstd -dc <archive> | tar -xpf - -C /`.
4. Install the older binaries (see "Rollback").

### Run it by hand

```bash
narsor-migrate --dry-run                    # plan and checks only
narsor-migrate                              # asks before it changes anything
narsor-migrate --config /etc/narsor/config.yaml --yes
narsor-migrate --root /srv/narsor --backup-dir /mnt/backup
```

`--root` and `--config` mean what they mean for `narsor-server`. Run it with
the same environment as the server, so that `NARSOR_*` variables give the
same roots.

### Before the update

1. Stop all tasks and the server (`narsor-server stop`), or let the
   installer stop them. Make sure no runner outlived them (see "Runners that
   still run").
2. Make sure the backup fits: `narsor-migrate --dry-run` of the new version
   prints its estimated size and the free space. A separate backup of the
   state and work roots is still a good idea.

### Update order

1. Update all binaries together with the installer (`narsor-server`,
   `narsor-controller`, `narsor-runner`, `narsor-cli`, `narsor`,
   `narsor-web`, `narsor-observer-worker`, `narsor-migrate`): they must sit
   next to each other and be of the same version. The installer runs the
   migration.
2. Kubernetes: apply the new `controller-rbac.yaml` before you deploy the
   new controller image (see
   [Plain manifests](instance-chart.md#plain-manifests)).
3. Start the server.
4. Then migrate and start the controllers on other machines (see
   "Controllers started by hand").

### Runners that still run

When `narsor-migrate` refuses with "Stop all tasks first", a runner of the
old installation is still alive. To recover by hand:

1. Kill the runner processes. Each one has the variable
   `NARSOR_LOCAL_WORKLOAD_UID` in its environment, for example:
   `grep -l NARSOR_LOCAL_WORKLOAD_UID /proc/[0-9]*/environ`.
2. Remove the runner containers:
   `docker rm -f $(docker ps -q --filter label=io.narsor.workload)`.
3. Run `narsor-migrate` again. After the migration the controller does not
   find these runners, reports them lost, and the control plane resumes
   the tasks (D58).

### Controllers started by hand

> **Note:** a later version refuses a server on another machine (see
> [Update to component files from the server](#update-to-component-files-from-the-server)).
> The steps below are only for the version of this section.

A controller started by hand (`narsor-controller local`) on another machine
now takes `--state-root` (by default `$XDG_STATE_HOME/narsor`) and
`--work-root` in place of `--credential-file` and `--storage`. Its credential
is no longer found at the old place
(`$XDG_STATE_HOME/narsor/workstation-controller/`). Either:

- **Migrate it.** Install the new version on that machine, stop the old
  controller and its runners, and run `narsor-migrate controller` there with
  the old directories and the new roots. It makes the same checks, a backup
  in `<state root>/backups/` and the same moves as for an installation:

  ```bash
  narsor-migrate controller \
    --legacy-dir "$XDG_STATE_HOME/narsor/workstation-controller" \
    --legacy-work-dir ~/narsor-laptop \
    --work-root ~/narsor-laptop
  narsor-controller local --control-plane https://narsor.example \
    --work-root ~/narsor-laptop
  ```

  `--legacy-dir` is the old credential directory, `--legacy-work-dir` the old
  `--storage` (default: `--legacy-dir`), `--state-root` the new state root
  (default `$XDG_STATE_HOME/narsor`). Its backup holds the entries that move.
- **Enroll it again** with a new enrollment code. Its old task storages are
  not used.

### After the update

These old entries are left in place for you to delete by hand when you
no longer need them (they are in the backup):

- `{old state}/executions/` and `{old state}/launch-specs/`: records of
  the former in-process execution;
- `{old state}/observers/`: records of the removed stored observers;
- anything else left in an old `local-controller/` directory.

### Rollback

There is no rollback by downgrade: an older server does not find the
moved files and starts as a new installation. To go back, stop the new
server, restore the backup (see "Restore the backup"), and install the
older binaries.

## Update to archive only at a terminal state (D80)

This update changes when the owner can archive a task, and what an
archived task keeps. The owner's offer and the owner API take *Archive*
only when the run reached a state that its workflow marks terminal. The
archive keeps a copy of the step rows (harness, model, effort, tokens and
cost) and of the workspace headers, and the history shows them. The stored
data needs no migration: a task archived before the update shows the last
timeline its runner reported.

### What changes

| Area | Before | After |
|---|---|---|
| Archive offer | In every state of the task. | Only at a terminal state of the workflow. Elsewhere the server refuses the archive with `action_unavailable` and a reason. |
| Archived task | The history says that the storage was deleted. | The timeline read returns the step rows frozen at the archive. |

### Before the update

1. **Find the tasks that you want to archive and that did not finish.**
   After the update, a task that waits, runs, is queued or stopped in a
   step that is not terminal cannot be archived. Archive these tasks
   before the update, or after it move each one to a terminal state with
   a manual transition first (an interrupted task: start it again, then
   move it).

### Update order

1. Update the server (`narsor-server`) first. The offer and the frozen
   run snapshot live in the control plane; the runners and controllers do
   not change.
2. Then update the clients (`narsor`, `narsor-cli`, `narsor-web`). An older
   client follows the new offer, so it shows archive only where the server
   offers it, but it keeps showing "storage deleted" for an archived task
   instead of its step rows.

### Rollback

An older server ignores the frozen run snapshot on the record and offers
archive in every state again. The tasks archived with the new server stay
archived.

## Update to the hierarchical configuration file

This update changes the configuration file from one flat list of keys to a
tree of sections, one section per program (`global`, `server`,
`controller`, `runner`, `tui`, `web`). The environment variables change
with it: `NARSOR_` plus the path of the setting, with `__` between the
levels (`server.oidc.issuer` is `NARSOR_SERVER__OIDC__ISSUER`). See
[Configuration](../user/configuration.md#the-tree-of-sections) for the
tree and the full table of old and new names. The update is a hard
cutover: there is no transition period and no migration tool.

### What changes

| Part | Before | After |
|---|---|---|
| Configuration file | Flat keys at the top level (`server_mode: network`) | Sections (`server: {mode: network}`). A flat key at the top level is an unknown root: it is ignored, not reported as an error. |
| Environment variables | `NARSOR_<KEY>` (`NARSOR_SERVER_MODE`) | `NARSOR_<SECTION>__<KEY>` (`NARSOR_SERVER__MODE`). The old variables are ignored. |
| Directories | Three separate paths; `--root` set all three; a relative path was relative to the working directory | `--root` sets `global.root` only; a relative `server.catalog`, `server.state` or `server.work` is resolved against it, an absolute one is used as is. The built-in values (`./.narsor`, and `.` for each directory) keep the old layout. (A later update changed the built-in `server.state` and `server.work` to `state` and `work`; see [Update to a directory per program](#update-to-a-directory-per-program-state-ownership).) |
| Observer worker switch | `on` / `off` | `server.observer.enabled: true` / `false` |
| Kubernetes runner arguments | ConfigMap key and variable `NARSOR_AGENT_ARGS` | `NARSOR_RUNNER__AGENT_ARGS`, in the controller ConfigMap and in the admission policy (`deploy/kubernetes/`) |
| Removed settings | `agent_timeout`, `escalation_threshold` | Removed, not moved: nothing read them. An agent state without `timeout` has no limit unless its workflow sets one. |
| Errors | Each program checked the whole file | Each program checks `global` and its own sections only, and refuses to start only on its own errors. The cross-key rules (network mode, observer worker) run before the server starts anything. |
| `config show` | One table of all keys, JSON `version: 1` | One table merged from every program installed next to `narsor-cli`, grouped by section, with the programs that read each setting; JSON `version: 2` |

**An un-migrated installation does not stop.** The old names are ignored,
so a server that still has a flat file or old variables starts on the
built-in values: trusted mode on loopback, the observer worker off, the
default directories. `narsor-server`, `narsor-web`, `narsor`, `narsor-cli`
and `narsor-controller local` write a warning at start (a warning, not an error) that names every old key in the file and
every old variable in the environment, with its new name. Do not rely on
the warning: rewrite the configuration before the update.

No file works for both versions: the old programs refuse the section
names as unknown keys, and the new programs ignore the flat keys.

### Before the update

1. **Keep a copy of the old configuration file** for a rollback.
2. **Rewrite the configuration file as a tree.** Use the table in
   [Configuration](../user/configuration.md#old-and-new-names). Write
   `server.observer.enabled: true` for the old `on`. Remove
   `agent_timeout` and `escalation_threshold`. Alternatively, run
   `narsor-cli init` of the new release in a temporary directory: it writes
   a tree with each setting's environment variable in an `# Env:` comment;
   take the old names from the table in Configuration.
3. **Rename the environment variables** in every service definition, shell
   profile, container spec and ConfigMap that sets `NARSOR_*` settings.
   Variables that are not settings keep their names (`NARSOR_SERVER`,
   `NARSOR_TOKEN*`, `NARSOR_CONTROL_PLANE`, `NARSOR_ENROLLMENT_CODE`, …).
4. **Kubernetes backend:** rename the key `NARSOR_AGENT_ARGS` of the
   controller ConfigMap to `NARSOR_RUNNER__AGENT_ARGS` and apply the new
   `deploy/kubernetes/admission-policy.yaml` together with the new
   controller. An old admission policy refuses the new variable, and a new
   policy refuses the old one.

### Update order

1. Stop the server (`narsor-server`) and `narsor-web`.
2. Install all the new binaries in one directory. `config show` asks each
   program next to `narsor-cli` for its check, so mixed versions give
   wrong results.
3. Put the rewritten configuration file in place and set the renamed
   variables.
4. Run `narsor-cli config show`. Each setting that you set must show the
   source `file` or `env`, not `built-in`; every program must show `ok`
   (or `not installed`). The command exits 1 when a program reports a
   problem.
5. Start the server, the controllers and `narsor-web`. Check that the
   server and `narsor-web` do not write the warning about the old flat
   layout.

### Rollback

Install the old binaries and put the copy of the old configuration file and
the old variables back. The new file does not work with the old programs.

## Update to catalogue automations (D78)

This update moves the configuration of observers from the state to the
catalogue. Automations (`{catalog}/automations/{name}/`) and queues
(`{catalog}/queues/{name}.yaml`) are files, as workflow definitions are.
An automation can have entry and exit scripts (`in.sh`, `out.sh`) that run
when a gate episode enters and leaves its queue. See
[Automations and queues](../user/automations.md). The update is a hard
cutover: Narsor does not migrate the observers stored in
`{state}/observers/`.

> The paths in this section are those of the release that made this update.
> After the [update to a directory per program](#update-to-a-directory-per-program-state-ownership),
> the queue state is in `{state}/narsor-server/observer-queues/`, and old
> observer records are looked for in `observers/` below the old state root.

### What changes

| Part | Before | After |
|---|---|---|
| Configuration | Observer records in `{state}/observers/`, with script versions and approvals | Catalogue files. No create, approve, pause, resume or delete step: a queue in the catalogue is active. The old records are not read. |
| Runtime state | Per observer | Per pair (queue, automation): `{state}/observer-queues/automations/{queue}/{automation}/`. The queue entries (`{state}/observer-queues/entries/`) keep their shape. |
| Script input | contract version 2 (`observer`) | contract version 3: `phase` (`in`, `check`, `out`), `queue`, `automation`, and `exit` for `out`. |
| Secrets | `{secrets dir}/{owner}/{name}` | `{secrets dir}/{name}`, one flat directory |
| CLI | `narsor-cli observer …` | Removed. `narsor-cli queue list` and `narsor-cli queue show QUEUE`, read-only. |
| HTTP API | Owner routes `/control/v1/observers…` | Removed (`404`). `GET /control/v1/observer-queues` and `GET /control/v1/observer-queues/{queue}` remain, read-only. |
| TUI and web UI | Forms to create, edit, approve, pause, resume and delete observers | Read-only queue views. A waiting gate offers *Start again*. |
| Worker | Asks for a run every 10 seconds | The server holds the claim up to 25 seconds. |

### Before the update

1. **Write the catalogue files.** For each observer that you keep, write an
   automation (`automation.yaml` with its description, params and secret
   names, and `check.sh`) and a queue file (its automations, mode,
   schedule and condition; a script names the workflow of its tasks in
   `narsor-cli task create`). Change each script to contract version 3.
   Start from [`examples/catalog/`](../../examples/catalog/). The example
   review automations add and remove the review label themselves: remove
   the label steps from your workflows (as
   `workflows/compound-engineering-change.yaml` did). Put the files into
   the catalogue before the update, so that the new server finds them at
   its first start.
2. **Move the secrets.** Move each secret file from the owner's
   subdirectory up into the secrets directory itself
   (`{secrets dir}/{name}`).
3. **Tasks that wait at a watched gate need not finish.** Their queue
   entries keep their shape, and the new `check` scripts serve them. The
   entry and exit scripts do not run for an episode that began before the
   update; to get them, choose *Start again* on the gate after the
   update (this needs the new runner).

### Update order

1. Stop the server (`narsor-server`). It stops the observer worker first.
2. Install the new binaries of the server and the observer worker, and the
   new clients (`narsor`, `narsor-cli`, `narsor-web`). An old client gets
   `404` for the removed observer routes. Install the new runner
   (`narsor-runner`, or the new runner image for the `kubernetes` backend)
   in the same window: an old runner refuses the restart of a waiting gate,
   and the TUI and the web UI show the refusal.
3. Start the server. While `{state}/observers/` still holds observer
   records, it logs one warning at start.
4. Check the catalogue: `narsor-cli queue list` shows each queue, and under
   the queues each catalogue file that cannot be used, with the reason.
   Fix each problem in its file.

### After the update

1. **Look at the first runs.** `narsor-cli queue show QUEUE` shows the
   automations of the queue with their state, runs and errors, and its
   entries.
2. **Delete the old observer records** when the queues work:
   `{state}/observers/`. Narsor does not read them any more, and the start
   warning goes away.

### Rollback

A rollback to the previous server loses the state of the entry and exit
scripts. The previous server does not know the fields
`WatchedGate.automation` and `TaskRecord.exiting_gates`, and it drops them
when it writes the task again. Then:

- an exit that waits for `out` (an answer or an operator command) is no
  longer held: it goes to the runner at the next poll, and `out` does not
  run for it;
- `in` and `out` that did not run yet never run, and the task view no
  longer shows the attempts of the scripts.

Before a rollback, let the tasks leave the gates whose scripts run:

1. Stop new exits: do not answer gates and do not send operator commands.
2. Wait until no task is in the phase `entering` or `exiting`.
   `narsor-cli task show TASK` shows the phase in its `Gate` block, and
   `narsor-cli task show TASK --json` in `gate_automation.phase`.
3. Then stop the server and install the previous binaries.

The two sections below are for updates to earlier versions. The observer
commands that they name are removed by the update above.

## Update that removes the observer source field

This update removes the free-text `source` field of observers. Narsor did
not use it for anything: the script reads the external system with its
`condition` and `secrets`. The update is a hard cutover of the observer
API between the server and its clients.

### What changes

| Part | Before | After |
|---|---|---|
| HTTP API | `POST /control/v1/observers` requires `source`; observer views have `source` | A create request with `source` is refused (`400`, `invalid_request`). Observer views have no `source`. |
| CLI | `observer create NAME --source TEXT …`; `observer show` prints `Source:` | `--source` is an unknown argument (exit code `2`). No `Source:` line. |
| TUI and web UI | The create form has a source field; the detail shows the source | No source field. |
| Script input | `observer` has `id`, `name` and `source` | `observer` has `id` and `name`. The contract version stays `2`. |
| Observer records | `config.source` is stored | Old records load. The next save removes `source`. No migration is necessary. |

### Before the update

Find the approved observer scripts that read `observer.source` (for
example `jq -r .observer.source`). After the update, such a script gets
`null` and no error. Change the script to read the value from its
`condition`, then save it and approve the new version.

### Update order

Update the server and all clients (`narsor`, `narsor-cli`, `narsor-web`)
in the same maintenance window. Clients of different versions do not work
with the server:

- An old CLI or TUI cannot read the observer views of a new server:
  `observer list`, `observer show` and the queues view fail.
- A new client cannot create an observer on an old server: the old server
  requires `source`.

### After the update

Reload each open web UI tab. A tab that still has the old page sends
`source`, and the server refuses each observer that it creates.

## Update that adds the entries of the interactive conductor chat

The conductor chat gets two new entry kinds: `operation` (a change the
conductor made or tried to make) and `notice` (a remark of the runner, for
example "a new session started"). No chat proposal is created any more, but
old chats keep their `proposal` entries.

### What changes

| Part | Effect |
|---|---|
| Chat page of the owner API (`ChatEntryDto.kind`, a view that the client reads) | New values `operation` and `notice`. A new client reads an old server. An old client cannot read a chat page that holds them: the whole page fails. The new client maps a kind it does not know to `unknown` and shows it as a plain line. |
| `chat.jsonl` (a stored record) | Old chats load without a migration. An old binary cannot read a chat with a new kind in a line that is not the last: the read of that chat fails. |
| Proposals | An old chat proposal that is still open can be confirmed or rejected as before. Failure-diagnosis proposals do not change. |

### Update order

Update the server, the runners and all clients (`narsor`, `narsor-cli`,
`narsor-web`) in the same maintenance window. An old client shows no chat
for a task whose chat holds a new entry.

After you start the new version, do not go back to an old runner for a task
whose chat already holds `operation` or `notice` entries.

### The storage move at start-up

The chat mode splits the storage of a task in a readable part and an
internal part. A runner of the new version moves the files of an old layout
when it starts, before it restores the conductor and before any pass:

| From (`state/executions/{id}/`) | To (`narsor/`) |
|---|---|
| `conductor/state.json`, `conductor/title.json` | `conductor/{id}/` |
| `conductor/annotations/` | `conductor/{id}/annotations/` |
| `checkpoint.*` | `checkpoints/{id}/` |

The chat history (`conductor/chat.jsonl`, `conductor/threads.json`) stays
where it is. The runner writes a new file, `runner-state.json`, in the
execution directory. It creates `conductor-work/` on the task storage. The
runner needs no step from you.

- The move is idempotent. A stop in the middle is finished at the next start.
  If an entry is in both places, the new one is the newer one, and the old
  one is dropped.
- The move does not follow symlinks. It removes a symlink or an entry of the
  wrong kind in an old path, with a warning in the runner's log. It also
  removes a hard-linked file from a moved tree. Nothing is moved from such an
  entry.
- A read-only runner (a stopped task that you open) does not move anything. It
  reads the old paths when the new ones do not exist yet.
- Do not write into the execution directory of a task while its runner
  starts. The move relies on that (see
  [the residual risks](../dev/conductor-chat-security.md)).
- Archives need no move, because archiving deletes the task storage.
- A variable edit that the conductor queued while a pass ran is a file in
  `narsor/conductor/{id}/pending-edits.json`. It survives a restart. The next
  pass applies it before its first state.

### Push and merge request credentials

The conductor never gets a credential. The runner does the repository work of
the chat:

- A **push** uses the git access of the runner, the same one that cloned the
  workspace. On a local host this is the git configuration of the user. In a
  pinned remote task it is the pinned token. If that token cannot write, the
  result is "not pushed", and the commit stays in the conductor's clone.
- A **merge or pull request** needs a secret with env delivery named
  `GH_TOKEN` (GitHub) or `GITLAB_TOKEN` (GitLab) in the task's profile (see
  [Secrets](../user/catalogue.md#secrets)). `GH_HOST` and `GITLAB_HOST`, if
  you declare them the same way, name an enterprise or self-managed host.
  Without them, only `github.com` and `gitlab.com` are forges. Without the
  token, the result is "not opened". The branch stays pushed.
- The token also serves the git calls of these operations on that host. It
  is passed through a one-shot credential helper and is never an argument of
  a git command and never written to `.git/config`.
- On Kubernetes the chat mode adds no right to the Pod. Push works only when
  the pinned token can write or a token secret is mapped.

### The helper binary

The MCP helper of the chat is the `narsor-runner` binary itself, run with the
subcommand `conductor-tools`. Update the runner binary or the runtime image
as before. No other file has to be installed. A task whose runner is older
has no chat mode: the chat answers as before.

### Settings

Two optional environment variables of the runner set time limits:
`NARSOR_CONDUCTOR_CHAT_TIMEOUT_SECS` (one chat turn, 60 to 14400 seconds,
default 3600) and `NARSOR_CONDUCTOR_REPO_TIMEOUT_SECS` (one git call of a
repository operation, 10 to 1200 seconds, default 1200). See
[the conductor](../user/conductor.md#settings).

### Rollback

There is no rollback of the storage move. A runner of an older version looks
for the conductor's `state.json`, `title.json`, annotations and checkpoints
in the execution directory. It does not find them. The runner does not move
them back, and the old layout is not restored. For such a task the older
runner starts a conductor without its state and does not find the checkpoints.
Do not go back to an old runner for a task that the new runner has started.
To go back, stop the task, restore the backup of the task storage that you
made before the update, and install the older binaries.

## Update to observer queues (D77)

This update removes the `wait` step and the watch lists of observers. A
`decision` gate with a `watch` block replaces them: observers of its queue
answer the gate with `narsor-cli task decide`. See
[Automations and queues](../user/automations.md) and
[the workflow schema](../dev/workflow-schema.md) (§3.3.D). The update is a
hard cutover: there is no transition period and no fallback between the old
and the new versions.

### What changes

| Part | Before | After |
|---|---|---|
| Workflow | `type: wait` step with `event_type`, `filter` and `watch` | Removed. A file with a `wait` step does not load. Use `watch: {queue, params}` on a `decision` step with `by: human`. |
| Templates | `{{ context.event }}` | Removed. |
| Runner protocol | `events` in the poll answer, `POST /runner/v1/events/{id}/ack`, `event_wait` in the snapshot | Removed. The snapshot has `gate_watch`. |
| Observer records | watch mode, watch list, `deliver_event` effect | Read as version 2: the queue is the observer's name, `watch_list` becomes `on_episodes`, `all` becomes `always`. The watch entries are dropped. A `deliver_event` observer is paused. |
| Script input | contract version 1 (`watch`, exit code `1` = check again) | Contract version 2 (`entry`; only exit code `0` is a success). |
| CLI | `task event`, `observer watch …`, `--deliver-events`, `--watch-list`, `--allow-prefix`, `--max-object-len` | Removed. New: `task decide`, `observer update`, `observer queue list\|show`, `observer script show`, `--queue`, `--mode`, `--cron`. |

### Before the update

1. **Find the tasks of workflows with a `wait` step.** Each execution keeps
   its own copy of the workflow definition (D48). After the update, a
   definition with a `wait` step does not load, so such a task cannot run
   or resume. This is true for each task of such a workflow, also when the
   task is not in the `wait` step now. Let these tasks finish, or archive
   them (`narsor-cli task archive TASK`). Then start them again from the
   changed workflow after the update.
2. **Change your workflows.** Replace each `wait` step with a `watch` block
   on the `decision` gate that comes after it, and remove each use of
   `{{ context.event }}`. Check each file with `narsor-cli task validate
   PATH` after the update. The bundled workflows are already changed.
3. **Prepare the scripts of event observers.** A script that delivered
   events (`narsor-cli task event`) must be changed to read contract
   version 2 and to answer with `narsor-cli task decide`. The example
   scripts of that version (`workflows/observers/examples/`, now replaced
   by `examples/catalog/`) showed how.
4. **Pause the running tasks** (`narsor-cli task pause TASK`). A runner of
   the old version must not run against the new control plane.

### Update order

Update all parts in the same maintenance window:

1. Stop the server (`narsor-server`). It stops the observer worker first.
2. Install the new binaries of the server, the controller
   (`narsor-controller`), the runner (`narsor-runner`, next to the
   controller for the `local` backend) and the observer worker. For the
   `kubernetes` backend, use the new runner image.
3. Install the new clients (`narsor`, `narsor-cli`, `narsor-web`). A client
   of the old version shows the new history warning `gate_queue_warning` as
   an unknown event.
4. Start the server.
5. Resume the paused tasks (`narsor-cli task resume TASK`). A new runner
   takes each of them.

### After the update

1. **Look at the observers.** `narsor-cli observer list` shows the state
   and the note of each observer, and `narsor-cli observer show OBSERVER`
   its queue and mode. A former `deliver_event` observer is `paused`, and
   its note says why. For each one:
   - set the queue of the gates that it must answer:
     `narsor-cli observer update OBSERVER --queue QUEUE --mode on_episodes`;
   - save the changed script: `narsor-cli observer script set OBSERVER
     --file FILE`;
   - read it and approve it: `narsor-cli observer script show OBSERVER`,
     then `narsor-cli observer approve OBSERVER --version N`;
   - resume it: `narsor-cli observer resume OBSERVER`.
2. **Old watch lists are gone.** The CLI refuses the removed flags and
   commands and names what replaces them. You do not add entries by hand
   any more: a gate with a `watch` block adds them.
3. **Check the queues.** `narsor-cli observer queue list` shows each queue
   with its mode and its number of entries. A gate whose queue has no active
   `on_episodes` observer writes `gate_queue_warning` to the task history
   and waits for a person.
4. **Script errors after the update.** A script of contract version 1 that
   was not changed fails on its first run (the example scripts stop when
   `contract_version` is not `2`). `narsor-cli observer show OBSERVER` shows
   the error.

## Update to the read-only runner (D63)

A stopped task is read by a read-only runner (see
[Lifecycle](../user/tasks.md#lifecycle)).

Upgrade in this order. First the control plane (the daemon), then the
controllers, then the clients (CLI, TUI) together with their server. The
cluster's admission policy must let a Pod named `...-reader` mount its own
task PVC `readOnly` (the example rules of the [cluster
contract](cluster-contract.md) do). When the policy refuses the reader Pod,
the reads of stopped tasks stay at `reader_starting`. An older controller
does not start readers. An older client does not know `reader_starting` and
shows an ordinary "unavailable". Two points are not tested on a real
cluster: `flock` on a read-only PVC (NFS and other real volumes), and the
CEL expressions of the example policy.

## Update to automatic resume (D58)

The control plane resumes an interrupted task on its own (see
[Lifecycle](../user/tasks.md#lifecycle)).

Upgrade the control plane (the daemon) first, then the controllers. An older
control plane refuses a newer controller's `LossConfirmed`; the controller
says so once per task in its log and the task stays `Unknown` until its
owner acts. An older controller never sends it, so its `Unknown` tasks wait
for the owner as before. Clients (CLI, TUI) built before this version cannot
decode the new events (`AutoResumed`, `AutoResumeExhausted`) and
observations (`LossConfirmed`) in the history and the event stream, so
upgrade them together with the server; clients of this version and later
read anything newer as "unrecognised" and keep going.

## Update to requests of the worker, the reader and the task Pods

`backend.yaml` can set requests below limits for the task, automation worker
and reader Pods (see [Pod resources](instance-chart.md#pod-resources)).

An existing `backend.yaml` stays valid. Its flat values mean requests equal
limits, as before, and without `automation_worker_resources` and
`reader_resources` the worker and the reader keep their sizes. The chart
seeds `backend.yaml` once and does not change it at an upgrade. To use the
new keys, edit `narsor-controller-config` and restart the controller (steps:
[Existing instances](instance-chart.md#existing-instances)). Rollback: a
controller of an older version refuses the new keys and the nested shape,
and does not start. Before the rollback, delete `automation_worker_resources`
and `reader_resources`, and make `default_task_resources` flat again: keep
only its limits, as `{ cpu_millicores, memory_mib }`.
