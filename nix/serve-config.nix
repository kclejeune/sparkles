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
        && builtins.isString v.path
        && lib.hasPrefix "/" v.path
        && !lib.hasPrefix builtins.storeDir v.path
      )
    );
  public =
    backup: value:
    if builtins.isList value then
      lib.all (public backup) value
    else if builtins.isString value then
      # Reject authority userinfo even in nested endpoint and replica URLs.
      builtins.match "[A-Za-z][A-Za-z0-9+.-]*://[^/?#]*@.*" value == null
    else if !builtins.isAttrs value then
      true
    else
      lib.all (
        field:
        let
          name = lib.toLower (builtins.replaceStrings [ "_" "-" ] [ "" "" ] field);
          v = value.${field};
        in
        if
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
          backup && builtins.isAttrs v && public backup v
        else if name == "keys" then
          backup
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
          public backup v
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
      && public false cfg.config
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
  publicInput = value: checked (public false value) value;
  backupInput = value: checked (public true value) value;
  assertions = [
    {
      assertion =
        safeConfig
        && public true cfg.backup.settings
        && public false cfg.replication.settings
        && public false (cfg.settings or null)
        && public false (cfg.models.settings or null)
        && public false (cfg.rateLimits or null);
      message = "Sparkles public declarations require credential references. Supply auth, backup and replication as paths in the unified document.";
    }
    {
      assertion = cfg.config == null || (cfg.configFile == null && (cfg.config.version or null) == 1);
      message = "Sparkles config needs version = 1 and excludes configFile.";
    }
    {
      assertion =
        cfg.secretsKey == null
        || (
          builtins.match "(ring-)?file:/[^/].*" cfg.secretsKey != null
          && !lib.hasPrefix builtins.storeDir keyPath
          && !lib.hasInfix "/../" keyPath
          && !lib.hasInfix "/./" keyPath
          && !lib.hasInfix "//" keyPath
        );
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
