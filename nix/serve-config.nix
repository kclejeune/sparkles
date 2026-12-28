# Public declarations for the system service and the optional user launcher.
{
  lib,
  pkgs,
  cfg,
}:
let
  inherit (lib) mkOption types;
  json = pkgs.formats.json { };
  # Validate values before calling a generator. Build-time CLI validation
  # alone would already have copied its input into the public store.
  # A path literal can be copied into the store when a generator coerces it.
  # Require plain absolute runtime names, without store context or traversal.
  externalFile =
    v:
    builtins.isString v
    && !builtins.hasContext v
    && lib.hasPrefix "/" v
    && v != "/"
    && !lib.any (dir: v == dir || lib.hasPrefix "${dir}/" v) [
      builtins.storeDir
      "/nix/store"
    ]
    && !lib.any (
      part:
      lib.elem part [
        ""
        "."
        ".."
      ]
    ) (lib.tail (lib.splitString "/" v));
  named =
    v:
    builtins.isAttrs v
    && builtins.attrNames v == [ "secret" ]
    && builtins.isString v.secret
    && builtins.match "[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}" v.secret != null;
  # Repository keys are distinct from model and notification secret names.
  keyRef =
    v:
    builtins.isAttrs v
    && (
      (
        (v.source or null) == "env"
        &&
          builtins.attrNames v == [
            "source"
            "var"
          ]
        && builtins.isString v.var
        && builtins.match "[A-Za-z_][A-Za-z0-9_]*" v.var != null
      )
      || (
        (v.source or null) == "credential"
        &&
          builtins.attrNames v == [
            "name"
            "source"
          ]
        && builtins.isString v.name
        && builtins.match "[A-Za-z0-9_.-]+" v.name != null
      )
      || (
        lib.elem (v.source or null) [
          "file"
          "identity-file"
          "passphrase-file"
        ]
        &&
          builtins.attrNames v == [
            "path"
            "source"
          ]
        && externalFile v.path
      )
    );
  # Only the immediate keys of these maps are operator-chosen names. Check
  # every value, using a wildcard for the name in its schema path.
  objectMaps = [
    "settings.datasets"
    "settings.server.connections.connections"
    "settings.server.notifications.channels"
    "connections.connections"
    "models.providers"
    "models.providers.*.models"
    "models.models.providers"
    "models.models.providers.*.models"
    "sources.registries"
    "backup.credentials"
    "backup.repositories"
    "backup.policies"
  ];
  nameMaps = objectMaps ++ [
    "settings.defaults.prefixes"
    "settings.datasets.*.prefixes"
    "settings.defaults.assistant.sendByProvider"
    "settings.datasets.*.assistant.sendByProvider"
    "settings.server.notifications.routes"
    "rateLimits.classes"
  ];
  credentialParam = "(((access|session|refresh)[_-]?)?token|api[_-]?key|key|secret|password|sig(nature)?|client[_-]?secret|auth(orization)?|x-amz-signature|x-goog-signature)";
  # Follow the runtime's URL checks before a generator sees the value.
  # Names and array elements use the same schema paths as the Helm chart.
  plainUrl =
    section:
    builtins.match "(models|connections)[.].*[.]endpoint" section != null
    || lib.elem section [
      "settings.server.notifications.baseUrl"
      "settings.server.notifications.channels.*.url"
      "settings.server.notifications.channels.*.server"
      "sources.registries.*.endpoint"
      "sources.resources[].homepage"
      "sources.resources[].licenseUrl"
      "sources.resources[].versions[].licenseUrl"
      "sources.resources[].versions[].distributions[].url"
    ];
  safeString =
    section: value:
    (!plainUrl section || builtins.match ".*[?#].*" value == null)
    && (
      builtins.match "[A-Za-z][A-Za-z0-9+.-]*://.*" value == null
      || (
        builtins.match "[^:]+://[^/?#]*@.*" value == null
        && builtins.match ".*[?&#;]${credentialParam}=.*" (lib.toLower value) == null
      )
    );
  public =
    section: value:
    if builtins.isPath value || lib.isDerivation value then
      false
    else if builtins.isList value then
      lib.all (public "${section}[]") value
    else if builtins.isString value then
      safeString section value
    else if !builtins.isAttrs value then
      true
    else
      lib.all (
        field:
        let
          name = lib.toLower (builtins.replaceStrings [ "_" "-" ] [ "" "" ] field);
          v = value.${field};
          child =
            if lib.hasInfix "." field || field == "*" then
              "unknown"
            else if section == "" then
              field
            else
              "${section}.${field}";
        in
        if lib.elem section nameMaps then
          (!lib.elem section objectMaps || builtins.isAttrs v) && public "${section}.*" v
        else if
          lib.elem child [
            "auth"
            "server.authConfig"
            "backup.credentials.*.path"
            "backup.repositories.*.credentials.path"
          ]
          || lib.elem name [
            "tokenfile"
            "clientkeyfile"
            "passwordfile"
            "secretfile"
          ]
        then
          externalFile v
        else if
          lib.elem name [
            "apikey"
            "password"
            "token"
            "urlsecret"
            "signingsecret"
          ]
        then
          named v
        else if name == "auth" && value ? kind then
          named v
        else if
          lib.elem name [
            "auth"
            "cacert"
          ]
          && builtins.isAttrs v
          && v ? secret
        then
          named v
        else if name == "credentials" then
          lib.elem child [
            "backup.credentials"
            "backup.repositories.*.credentials"
          ]
          && builtins.isAttrs v
          && public child v
        else if name == "keys" then
          section == "backup.repositories.*.encryption"
          && builtins.isList v
          && lib.all (
            k:
            builtins.isAttrs k
            &&
              builtins.attrNames k == [
                "key"
                "label"
              ]
            && builtins.isString k.label
            && keyRef k.key
          ) v
        else if
          lib.elem name [
            "secret"
            "key"
            "masterkey"
            "sealingkey"
            "keyring"
            "signingkey"
            "encryptionkey"
            "repositorykey"
            "clientkey"
            "apikeys"
            "passwords"
            "bearer"
            "secrets"
            "secretskey"
            "privatekey"
            "secretkey"
            "hash"
            "tokens"
            "passwordhash"
            "tokenhash"
            "authorization"
            "proxyauthorization"
            "xapikey"
            "cookie"
            "clientsecret"
            "accesskeyid"
            "secretaccesskey"
            "sessiontoken"
            "accesstoken"
            "refreshtoken"
            "bearertoken"
            "passphrase"
          ]
        then
          false
        else
          public child v
      ) (builtins.attrNames value);
  safeConfig =
    cfg.config == null
    || (
      builtins.isAttrs (cfg.config.server or { })
      && lib.all (
        field:
        lib.elem field [
          "version"
          "$schema"
          "include"
          "settings"
          "models"
          "rateLimits"
          "connections"
          "sources"
          "auth"
          "backup"
          "replication"
          "server"
          "datasets"
          "pinned"
          "locked"
        ]
      ) (builtins.attrNames cfg.config)
      && lib.all (field: !(builtins.hasAttr field cfg.config) || builtins.isString cfg.config.${field}) [
        "auth"
        "backup"
        "replication"
      ]
      &&
        lib.all
          (
            field:
            !(builtins.hasAttr field (cfg.config.server or { })) || builtins.isString cfg.config.server.${field}
          )
          [
            "authConfig"
            "backupConfig"
            "replicationConfig"
          ]
      && public "" cfg.config
    );
  checked =
    safe: value:
    if safe then
      value
    else
      throw "Sparkles public declarations must contain only credential references.";
  files =
    lib.optional (cfg.config != null) (json.generate "sparkles.json" (checked safeConfig cfg.config))
    ++ lib.optional (cfg.configFile != null) cfg.configFile
    ++ cfg.configFiles;
  keyPath = lib.removePrefix "ring-file:" (lib.removePrefix "file:" cfg.secretsKey);
in
{
  options = {
    config = mkOption {
      type = types.nullOr (types.attrsOf json.type);
      default = null;
      example = {
        version = 1;
        server.maxRows = 10000;
      };
      description = "Public version 1 configuration rendered to JSON in the Nix store. Use only references to secrets.";
    };
    configFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      description = "Absolute JSONC or YAML file for --config, as an alternative to config.";
    };
    configFiles = mkOption {
      type = types.listOf types.path;
      default = [ ];
      description = "Additional --config documents in order. Each must declare disjoint sections.";
    };
    lockConfig = lib.mkEnableOption "the server configuration lock (--lock-config)";
    secretsKey = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "ring-file:/run/secrets/sparkles-ring";
      description = "Runtime sealing key reference, file:/PATH or ring-file:/PATH. Never provide key material or a Nix path literal.";
    };
  };
  inherit externalFile;
  publicInput = section: value: checked (public section value) value;
  assertions = [
    {
      assertion =
        safeConfig
        && public "backup" cfg.backup.settings
        && public "replication" cfg.replication.settings
        && public "settings" (cfg.settings or null)
        && public "models" (cfg.models.settings or null)
        && public "rateLimits" (cfg.rateLimits or null);
      message = "Sparkles public declarations need credential references and URLs without credentials. Use absolute strings outside the store for private files and avoid Nix path literals.";
    }
    {
      assertion = cfg.config == null || (cfg.configFile == null && (cfg.config.version or null) == 1);
      message = "Sparkles config needs version = 1 and excludes configFile.";
    }
    {
      assertion =
        cfg.secretsKey == null
        || (builtins.match "(ring-)?file:/[^/].*" cfg.secretsKey != null && externalFile keyPath);
      message = "Sparkles secretsKey must reference an absolute file: or ring-file: path outside the Nix store.";
    }
  ];
  inherit files;
  args =
    lib.concatMap (file: [
      "--config"
      file
    ]) files
    ++ lib.optional cfg.lockConfig "--lock-config"
    ++ lib.optionals (cfg.secretsKey != null) [
      "--secrets-key"
      cfg.secretsKey
    ];
}
