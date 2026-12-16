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
{{- $login := .Values.login | default dict -}}
{{- $secret := $login.clientSecret | default dict -}}
{{- if $login.host -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$" (toString $login.host)) -}}
{{- fail (printf "login.host %q must be a DNS name in lower case, without a scheme or port" (toString $login.host)) -}}
{{- end -}}
{{- if not (and $secret.name $secret.key) -}}
{{- fail "login.clientSecret.name and login.clientSecret.key are required with login.host: an existing Secret of the release namespace" -}}
{{- end -}}
{{- if not .Values.oidc.clientId -}}
{{- fail "oidc.clientId is required with login.host: the confidential client of the gateway" -}}
{{- end -}}
{{- if .Values.oidc.clientRedirectUri -}}
{{- fail "oidc.clientRedirectUri is for a public client; with login.host the redirect URI is https://<login.host>/callback" -}}
{{- end -}}
{{- if and (eq .Values.routing.mode "path") (eq $login.host (toString .Values.ingress.host)) -}}
{{- fail (printf "login.host and ingress.host are both %q; the login needs a host of its own" $login.host) -}}
{{- end -}}
{{- else if $secret.name -}}
{{- fail "login.clientSecret needs login.host" -}}
{{- end -}}
{{- end -}}

{{/* Labels of every object. */}}
{{- define "narsor-gateway.labels" -}}
app.kubernetes.io/part-of: narsor
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end -}}
