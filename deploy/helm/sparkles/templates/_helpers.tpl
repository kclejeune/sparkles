{{/* The chart name. */}}
{{- define "sparkles.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/* The full name of the release's resources. */}}
{{- define "sparkles.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{- define "sparkles.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "sparkles.labels" -}}
helm.sh/chart: {{ include "sparkles.chart" . }}
{{ include "sparkles.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{- define "sparkles.selectorLabels" -}}
app.kubernetes.io/name: {{ include "sparkles.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "sparkles.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "sparkles.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/* The server image: the OCR variant with ocr.enabled. */}}
{{- define "sparkles.image" -}}
{{- $tag := default .Chart.AppVersion .Values.image.tag }}
{{- if .Values.ocr.enabled }}
{{- $repo := default .Values.image.repository .Values.ocr.image.repository }}
{{- printf "%s:%s" $repo (default (printf "%s-ocr" $tag) .Values.ocr.image.tag) }}
{{- else }}
{{- printf "%s:%s" .Values.image.repository $tag }}
{{- end }}
{{- end }}

{{/* Whether the chart renders a ConfigMap of configuration files. */}}
{{- define "sparkles.hasConfigMap" -}}
{{- if or .Values.config .Values.settings .Values.rateLimits .Values.models.config (eq .Values.models.delivery "pull") }}true{{ end }}
{{- end }}

{{/* Where the auth configuration comes from: secret, configMap or inline (a Secret the chart renders). */}}
{{- define "sparkles.authSource" -}}
{{- if .Values.auth.existingSecret }}secret{{ else if .Values.auth.existingConfigMap }}configMap{{ else }}inline{{ end }}
{{- end }}

{{- define "sparkles.backupSource" -}}
{{- if .Values.backup.existingSecret }}secret{{ else if .Values.backup.existingConfigMap }}configMap{{ else }}inline{{ end }}
{{- end }}

{{/* The host names passed as --public-host: the Service's, the Ingress and HTTPRoute hosts and server.publicHosts. */}}
{{- define "sparkles.publicHosts" -}}
{{- $svc := include "sparkles.fullname" . }}
{{- $ns := .Release.Namespace }}
{{- $hosts := list $svc (printf "%s.%s" $svc $ns) (printf "%s.%s.svc" $svc $ns) (printf "%s.%s.svc.%s" $svc $ns .Values.server.clusterDomain) }}
{{- if .Values.ingress.enabled }}
{{- range .Values.ingress.hosts }}
{{- $hosts = append $hosts .host }}
{{- end }}
{{- end }}
{{- if .Values.httpRoute.enabled }}
{{- range .Values.httpRoute.hostnames }}
{{- $hosts = append $hosts . }}
{{- end }}
{{- end }}
{{- range .Values.server.publicHosts }}
{{- $hosts = append $hosts . }}
{{- end }}
{{- toJson (uniq $hosts) }}
{{- end }}

{{/* Whether the server uses a model store volume mounted at models.mountPath. */}}
{{- define "sparkles.modelsVolume" -}}
{{- $d := .Values.models.delivery }}
{{- if or (has $d (list "pull" "image" "imageCopy")) (and (eq $d "download") .Values.models.persistence.enabled) }}true{{ end }}
{{- end }}

{{/* Checks of combinations the schema cannot express. */}}
{{- define "sparkles.validate" -}}
{{- if and (not .Values.auth.enabled) (not .Values.server.allowOpenNetwork) }}
{{- fail "Set auth.enabled with an auth configuration, or server.allowOpenNetwork=true to serve without authentication to every client that reaches the Service" }}
{{- end }}
{{- if and .Values.auth.enabled (not .Values.auth.existingSecret) (not .Values.auth.existingConfigMap) (not .Values.auth.config) }}
{{- fail "auth.enabled needs auth.config, auth.existingSecret or auth.existingConfigMap" }}
{{- end }}
{{- if and .Values.backup.enabled (not .Values.backup.existingSecret) (not .Values.backup.existingConfigMap) (not .Values.backup.config) }}
{{- fail "backup.enabled needs backup.config, backup.existingSecret or backup.existingConfigMap" }}
{{- end }}
{{- if and .Values.persistence.enabled (or (ne (len .Values.persistence.accessModes) 1) (not (has (first .Values.persistence.accessModes) (list "ReadWriteOnce" "ReadWriteOncePod")))) }}
{{- fail "The data volume needs one single-writer access mode (ReadWriteOnce or ReadWriteOncePod)" }}
{{- end }}
{{- if and .Values.persistence.enabled .Values.persistence.existingClaim .Values.models.persistence.enabled (eq .Values.persistence.existingClaim .Values.models.persistence.existingClaim) }}
{{- fail "The model store and the database must use separate claims" }}
{{- end }}
{{- if and (eq .Values.secretsKey.source "ring-file") (not .Values.secretsKey.existingSecret) }}
{{- fail "ring-file needs secretsKey.existingSecret" }}
{{- end }}
{{- $keys := .Values.configKeys }}
{{- if and .Values.existingConfigMap (not (or $keys.config $keys.settings $keys.models $keys.rateLimits)) }}
{{- fail "existingConfigMap requires at least one configKeys selection" }}
{{- end }}
{{- if and (not .Values.existingConfigMap) (or (ne $keys.config "sparkles.json") $keys.settings $keys.models $keys.rateLimits) }}
{{- fail "configKeys requires an existingConfigMap" }}
{{- end }}
{{- if .Values.existingConfigMap }}
{{- range $key, $inline := dict "config" .Values.config "settings" .Values.settings "models" .Values.models.config "rateLimits" .Values.rateLimits }}
{{- if and $inline (index $.Values.configKeys $key) }}
{{- fail (printf "choose inline or existingConfigMap for %s" $key) }}
{{- end }}
{{- end }}
{{- end }}
{{- $declared := default dict .Values.config.server }}
{{- range $key := list "port" "shutdownGrace" "watchConfig" }}
{{- if and (hasKey $declared $key) (ne (index $.Values.server $key) nil) (ne (toString (index $declared $key)) (toString (index $.Values.server $key))) }}
{{- fail (printf "server.%s conflicts with config.server.%s" $key $key) }}
{{- end }}
{{- end }}
{{- if and .Values.bolt.enabled (or (eq (int .Values.bolt.port) (int (include "sparkles.port" .))) (eq (int .Values.bolt.port) (int .Values.service.port))) }}
{{- fail "Bolt needs a separate port from HTTP" }}
{{- end }}
{{- range .Values.server.extraArgs }}
{{- if regexMatch "^--(port|host|unix-socket|data|data-dir|shutdown-grace|bolt-bind|secrets-key)(=|$)" . }}
{{- fail "Configure the listener, storage and termination settings through chart values" }}
{{- end }}
{{- end }}
{{- $grace := .Values.server.shutdownGrace }}
{{- if hasKey $declared "shutdownGrace" }}{{ $grace = $declared.shutdownGrace }}{{ end }}
{{- if eq $grace nil }}{{ $grace = 20 }}{{ end }}
{{- if lt (int64 .Values.terminationGracePeriodSeconds) (add 5 (ceil $grace)) }}
{{- fail "terminationGracePeriodSeconds must cover server.shutdownGrace and five seconds for cancellation" }}
{{- end }}
{{- if and (has .Values.models.delivery (list "image" "imageCopy")) (not .Values.models.image.reference) }}
{{- fail "models.delivery image and imageCopy need models.image.reference" }}
{{- end }}
{{- if and (eq .Values.models.delivery "pull") (not .Values.models.manifest.models) }}
{{- fail "models.delivery pull needs models.manifest.models" }}
{{- end }}
{{- if and .Values.ocr.enabled (not .Values.ocr.models.existingClaim) (not .Values.ocr.models.imageReference) }}
{{- fail "ocr.enabled needs ocr.models.existingClaim or ocr.models.imageReference" }}
{{- end }}
{{- end }}

{{/* Inspect nested maps and arrays before rendering any public files. Never
     interpolate rejected values into diagnostics. */}}
{{- define "sparkles.public" -}}
{{- $section := .section }}
{{- $v := .value }}
{{- if kindIs "string" $v }}
{{- $plainUrl := or (regexMatch "^(models|connections)[.].*[.]endpoint$" $section) (has $section (list
  "instances.*.url"
  "settings.server.notifications.baseUrl"
  "settings.server.notifications.channels.*.url"
  "settings.server.notifications.channels.*.server"
  "sources.registries.*.endpoint"
  "sources.resources[].homepage"
  "sources.resources[].licenseUrl"
  "sources.resources[].versions[].licenseUrl"
  "sources.resources[].versions[].distributions[].url")) }}
{{- if and $plainUrl (regexMatch "[?#]" $v) }}
{{- fail "Inline endpoints, notification URLs and source URLs must omit queries and fragments" }}
{{- end }}
{{- if eq $section "instances.*.url" }}
{{/* Match base_url: every percent must start a hex escape, and %25 would
     leave a percent after one decode. */}}
{{- if or (regexMatch "(?i)[;=]|%3[bd]|%25" $v) (contains "%" (regexReplaceAll "%[[:xdigit:]]{2}" $v "")) }}
{{- fail "Public instance URLs must omit path parameters and malformed or nested percent escapes" }}
{{- end }}
{{- end }}
{{- if regexMatch "^[a-zA-Z][a-zA-Z0-9+.-]*://" $v }}
{{- $param := "(?i)[?&#;](((access|session|refresh)[_-]?)?token|api[_-]?key|key|secret|password|sig(nature)?|client[_-]?secret|auth(orization)?|x-amz-signature|x-goog-signature)=" }}
{{- if or (regexMatch "^[^:]+://[^/?#]*@" $v) (regexMatch $param $v) }}
{{- fail "Public ConfigMap URLs must not contain credentials" }}
{{- end }}
{{- end }}
{{- else if kindIs "map" $v }}
{{- $hasKind := hasKey $v "kind" }}
{{/* Only the keys are names. Recurse into the values with a wildcard
     segment so a name like 'key' never becomes a schema field. */}}
{{- $objects := has $section (list
  "instances" "settings.datasets" "settings.server.connections.connections"
  "settings.server.notifications.channels" "connections.connections" "sources.registries"
  "models.providers" "models.providers.*.models" "models.models.providers"
  "models.models.providers.*.models") }}
{{- $names := or $objects (has $section (list
  "settings.defaults.prefixes" "settings.datasets.*.prefixes"
  "settings.defaults.assistant.sendByProvider" "settings.datasets.*.assistant.sendByProvider"
  "settings.server.notifications.routes" "rateLimits.classes")) }}
{{- range $field, $value := $v }}
{{- $name := lower $field | replace "-" "" | replace "_" "" }}
{{- $child := trimPrefix "." (printf "%s.%s" $section $field) }}
{{- if or (contains "." $field) (eq $field "*") }}{{ $child = "unknown" }}{{ end }}
{{- if and $objects (not (kindIs "map" $value)) }}
{{- fail "Expected a named configuration object" }}
{{- else if $names }}
{{- include "sparkles.public" (dict "section" (printf "%s.*" $section) "value" $value) }}
{{- else if or (has $name (list "apikey" "password" "token" "urlsecret" "signingsecret")) (and (eq $name "auth") $hasKind) (and (has $name (list "auth" "cacert")) (kindIs "map" $value) (hasKey $value "secret")) }}
{{- if not (and (kindIs "map" $value) (eq (len $value) 1) (kindIs "string" $value.secret) (regexMatch "^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$" $value.secret)) }}
{{- fail "ConfigMap credentials must be named references of the form {secret: NAME}" }}
{{- end }}
{{- else if has $name (list
  "secret" "credentials" "masterkey" "sealingkey" "keyring" "signingkey"
  "encryptionkey" "repositorykey" "clientkey" "apikeys" "passwords" "bearer"
  "secrets" "secretskey" "privatekey" "secretkey" "key" "keys" "hash" "tokens"
  "passwordhash" "tokenhash" "authorization" "proxyauthorization" "xapikey" "cookie"
  "clientsecret" "accesskeyid" "secretaccesskey" "sessiontoken" "accesstoken"
  "refreshtoken" "bearertoken" "passphrase") }}
{{- fail "Unsupported credential field in public ConfigMap input" }}
{{- else }}
{{- include "sparkles.public" (dict "section" $child "value" $value) }}
{{- end }}
{{- end }}
{{- else if kindIs "slice" $v }}
{{- range $v }}
{{- include "sparkles.public" (dict "section" (printf "%s[]" $section) "value" .) }}
{{- end }}
{{- end }}
{{- end }}

{{- define "sparkles.port" -}}
{{- coalesce (default dict .Values.config.server).port .Values.server.port 3030 -}}
{{- end -}}
