{{/* Every refusal of the chart, each naming its value. */}}
{{- define "narsor-gateway.validate" -}}
{{- $image := toString .Values.image -}}
{{- if not (regexMatch "^[a-z0-9.:_-]+(/[a-z0-9._-]+)+@sha256:[0-9a-f]{64}$" $image) -}}
{{- fail (printf "image %q must be an image by digest with its registry (<registry>/<repository>@sha256:<64 hex>)" $image) -}}
{{- end -}}
{{- if not .Values.oidc.issuer -}}
{{- fail "oidc.issuer is required" -}}
{{- end -}}
{{- if not .Values.oidc.audience -}}
{{- fail "oidc.audience is required" -}}
{{- end -}}
{{- if not .Values.trustedProxies -}}
{{- fail "trustedProxies is required: the addresses of the ingress controller" -}}
{{- end -}}
{{- if not (has .Values.routing.mode (list "host" "path")) -}}
{{- fail (printf "routing.mode %q must be host or path" (toString .Values.routing.mode)) -}}
{{- end -}}
{{- if and (eq .Values.routing.mode "host") (not .Values.routing.baseDomain) -}}
{{- fail "routing.baseDomain is required with routing.mode host (each user gets <user>.<baseDomain>)" -}}
{{- end -}}
{{- if and .Values.ingress.enabled (eq .Values.routing.mode "path") (not .Values.ingress.host) -}}
{{- fail "ingress.host is required when ingress.enabled is true in path mode" -}}
{{- end -}}
{{- end -}}

{{/* Labels of every object. */}}
{{- define "narsor-gateway.labels" -}}
app.kubernetes.io/part-of: narsor
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end -}}
