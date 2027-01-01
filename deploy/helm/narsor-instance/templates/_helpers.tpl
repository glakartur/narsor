{{/* The instance namespace. */}}
{{- define "narsor-instance.namespace" -}}
{{- default (printf "narsor-u-%s" .Values.user) .Values.namespace -}}
{{- end -}}

{{/* Every refusal of the chart, each naming its value. */}}
{{- define "narsor-instance.validate" -}}
{{- $user := toString .Values.user -}}
{{- if not (regexMatch "^[a-z0-9]([-a-z0-9]*[a-z0-9])?$" $user) -}}
{{- fail (printf "user %q must be lowercase letters, digits and '-', starting and ending with a letter or digit" $user) -}}
{{- end -}}
{{- if gt (len $user) 54 -}}
{{- fail (printf "user %q is longer than 54 characters" $user) -}}
{{- end -}}
{{- if eq (include "narsor-instance.namespace" .) .Release.Namespace -}}
{{- fail (printf "namespace %q is the release namespace; install the release in another namespace (for example narsor-system)" .Release.Namespace) -}}
{{- end -}}
{{- range $key := list "server" "controller" "runtime" -}}
{{- $image := toString (index $.Values.images $key) -}}
{{- if not (regexMatch "^[a-z0-9.:_-]+(/[a-z0-9._-]+)+@sha256:[0-9a-f]{64}$" $image) -}}
{{- fail (printf "images.%s %q must be an image by digest with its registry (<registry>/<repository>@sha256:<64 hex>)" $key $image) -}}
{{- end -}}
{{- end -}}
{{- if not .Values.oidc.issuer -}}
{{- fail "oidc.issuer is required" -}}
{{- end -}}
{{- if not .Values.oidc.audience -}}
{{- fail "oidc.audience is required" -}}
{{- end -}}
{{- if not .Values.server.trustedProxies -}}
{{- fail "server.trustedProxies is required: the addresses of the TLS-terminating proxies" -}}
{{- end -}}
{{- if and .Values.server.ownerSubject .Values.owner.value -}}
{{- fail "server.ownerSubject and owner.value are both set; an instance has one owner: set only one of them" -}}
{{- end -}}
{{- end -}}

{{/* A resource value (`.value`, named `.name` in refusals) as one backend.yaml
     value. With `limits` it is the nested shape, and the flat cpuMillicores
     and memoryMib are ignored (Helm merges a user's map into the default
     one); without `limits` it is the flat shape, requests equal limits.
     `requests` without `limits` is refused: it would vanish silently. */}}
{{- define "narsor-instance.resources" -}}
{{- $value := .value -}}
{{- if hasKey $value "limits" -}}
{{- $limits := $value.limits -}}
{ limits: { cpu_millicores: {{ int $limits.cpuMillicores }}, memory_mib: {{ int $limits.memoryMib }} }
{{- with $value.requests }}, requests: { cpu_millicores: {{ int .cpuMillicores }}, memory_mib: {{ int .memoryMib }} }{{ end }} }
{{- else if $value.requests -}}
{{- fail (printf "%s sets requests without limits: set limits too" $.name) -}}
{{- else -}}
{ cpu_millicores: {{ int $value.cpuMillicores }}, memory_mib: {{ int $value.memoryMib }} }
{{- end -}}
{{- end -}}

{{/* "true" when the user-owned object `name` is to be rendered: seeding is
     on and no object of that name exists yet. */}}
{{- define "narsor-instance.seeded" -}}
{{- $root := .root -}}
{{- if $root.Values.seed -}}
{{- $existing := lookup "v1" "ConfigMap" (include "narsor-instance.namespace" $root) .name -}}
{{- if not $existing -}}true{{- end -}}
{{- end -}}
{{- end -}}

{{/* Labels of every object. */}}
{{- define "narsor-instance.labels" -}}
app.kubernetes.io/part-of: narsor
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
narsor.dev/user: {{ .Values.user | quote }}
{{- end -}}

{{/* Annotations of an object the user owns. */}}
{{- define "narsor-instance.kept" -}}
helm.sh/resource-policy: keep
{{- end -}}

{{/* The restricted container security context. */}}
{{- define "narsor-instance.restricted" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities:
  drop: ["ALL"]
{{- end -}}

{{/* The restricted Pod security context. */}}
{{- define "narsor-instance.podSecurity" -}}
runAsNonRoot: true
runAsUser: 65532
runAsGroup: 65532
fsGroup: 65532
seccompProfile:
  type: RuntimeDefault
{{- end -}}

{{/* The chart's default of server.secretsInit.resources, as in
     values.yaml. */}}
{{- define "narsor-instance.secretsInitDefaults" -}}
requests: {cpu: 50m, memory: 64Mi}
limits: {cpu: 250m, memory: 128Mi}
{{- end -}}

{{/* The resources of the init container observer-secrets. The values of a
     release older than server.secretsInit do not have the key
     (`helm upgrade --reuse-values`), so the defaults fill what is absent. */}}
{{- define "narsor-instance.secretsInitResources" -}}
{{- $defaults := include "narsor-instance.secretsInitDefaults" . | fromYaml -}}
{{- $set := (.Values.server.secretsInit | default dict).resources | default dict -}}
{{- mergeOverwrite $defaults $set | toYaml -}}
{{- end -}}

{{/* The gateway as a NetworkPolicy peer. */}}
{{- define "narsor-instance.gatewayPeer" -}}
- namespaceSelector:
    matchLabels:
      kubernetes.io/metadata.name: {{ .Values.gateway.namespace | quote }}
  podSelector:
    matchLabels:
      {{- toYaml .Values.gateway.podLabels | nindent 6 }}
{{- end -}}

{{/* "true" or "false": taskEgress.required. The values of a release older
     than taskEgress do not have the key (`helm upgrade --reuse-values`). */}}
{{- define "narsor-instance.taskEgressRequired" -}}
{{- if (.Values.taskEgress | default dict).required -}}true{{- else -}}false{{- end -}}
{{- end -}}

{{/* The server's config.yaml. */}}
{{- define "narsor-instance.serverConfig" -}}
global:
  root: /var/lib/narsor
server:
  # Relative to global.root.
  state: state
  work: work
  mode: network
  # The controller Deployment enrolls from outside.
  controller: external
  max_concurrent_tasks: {{ int .Values.backend.maxConcurrentTasks }}
  # taskEgress.required: the owner cannot turn the task egress filter off.
  task_egress:
    required: {{ include "narsor-instance.taskEgressRequired" . }}
  bind: "0.0.0.0:{{ .Values.server.publicPort }}"
  # Controllers, runners and the observer worker; no proxy check.
  internal:
    bind: "0.0.0.0:{{ .Values.server.internalPort }}"
  {{- with .Values.server.ownerSubject }}
  owner_subject: {{ . | quote }}
  {{- end }}
  {{- with .Values.owner.value }}
  owner_claim: {{ $.Values.owner.claim | default "sub" | quote }}
  owner_value: {{ . | quote }}
  owner_match: {{ $.Values.owner.match | default "first_binding" | quote }}
  {{- end }}
  oidc:
    issuer: {{ .Values.oidc.issuer | quote }}
    audience: {{ .Values.oidc.audience | quote }}
    {{- with .Values.oidc.clientId }}
    client_id: {{ . | quote }}
    {{- end }}
    {{- with .Values.oidc.clientScopes }}
    client_scopes:
      {{- range . }}
      - {{ . | quote }}
      {{- end }}
    {{- end }}
    {{- with .Values.oidc.clientExtraParams }}
    client_extra_params:
      {{- range $key, $value := . }}
      - {{ printf "%s=%s" $key $value | quote }}
      {{- end }}
    {{- end }}
    {{- with .Values.oidc.clientRedirectUri }}
    client_redirect_uri: {{ . | quote }}
    {{- end }}
  tls:
    termination: proxy
    trusted_proxies:
      {{- toYaml .Values.server.trustedProxies | nindent 6 }}
  # The controller runs the automations' scripts in a Pod of its own, from
  # the approved image of the automations.
  observer:
    enabled: true
    placement: task_image
    secrets_dir: /run/narsor/observer-secrets
{{- end -}}
