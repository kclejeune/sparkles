# Public declarations for the system service and the optional user launcher.
{
  lib,
  pkgs,
  cfg,
}:
let
  inherit (lib) mkOption types;
  json = pkgs.formats.json { };
  files =
    lib.optional (cfg.config != null) (json.generate "sparkles.json" cfg.config)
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
  assertions = [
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
