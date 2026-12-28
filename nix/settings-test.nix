# The module's declared settings without a VM: the generated settings file, its flags
# and reload triggers, the name assertions, and the build-time check that refuses a
# wrong value.
{ pkgs, sparkles }:
let
  evaluate =
    extra:
    (import "${pkgs.path}/nixos/lib/eval-config.nix" {
      system = pkgs.stdenv.hostPlatform.system;
      modules = [
        ./module.nix
        {
          nixpkgs.pkgs = pkgs;
          system.stateVersion = "26.05";
          boot.isContainer = true;
          services.sparkles = {
            enable = true;
            package = sparkles;
            dataDir = "/data/server";
          };
        }
        extra
      ];
    }).config;
  failures = config: builtins.filter (a: !a.assertion) config.assertions;
  service = config: config.systemd.services.sparkles;
  settingsSource = config: config.environment.etc."sparkles/settings.json".source;

  models = {
    providers.claude = {
      kind = "anthropic";
      endpoint = "https://api.anthropic.com";
      apiKey.secret = "anthropic";
    };
    roles.draft = [
      {
        provider = "claude";
        model = "claude-haiku-5-5";
      }
    ];
  };
  settings = {
    defaults = {
      assistant = {
        enabled = true;
        send = "schema";
      };
      prefixes = {
        kclj = "https://kclj.io/sparkles/";
        memory = "https://kclj.io/sparkles/memory/";
        notes = "https://kclj.io/sparkles/memory/notes/";
      };
      locked = [
        "assistant.send"
        "prefixes.kclj"
      ];
    };
    datasets = {
      slurp = {
        assistant = {
          ingest = true;
          send = "documents";
          sendByProvider.claude = "rows";
        };
        memory = {
          agentGraphs = [ "urn:x-sparkles:import/*" ];
          imports = {
            base = "urn:x-sparkles:import/";
            extract = "server";
          };
        };
      };
      scratch.assistant.historyDays = 7;
      tokens.prefixes.key = "https://example.org/ns#";
    };
    server.locked = [ "models.routing" ];
  };

  configured = evaluate {
    services.sparkles = {
      datasets = {
        demo = { };
        scratch.type = "mem";
      };
      inherit settings;
      models = {
        settings = models;
        secrets.anthropic.file = "/run/secrets/anthropic";
      };
      secretsKeyFile = "/run/secrets/sparkles-secrets-key";
    };
  };
  # a secrets key in the Nix store is refused
  storeKey = evaluate { services.sparkles.secretsKeyFile = "/nix/store/x-key"; };
  # a second module's lock adds to the first one's
  merged = evaluate {
    imports = [
      { services.sparkles.settings.defaults.locked = [ "assistant.send" ]; }
      { services.sparkles.settings.defaults.locked = [ "assistant.enabled" ]; }
    ];
  };
  plain = evaluate { };
  packaged = evaluate {
    services.sparkles = {
      config.version = 1;
      config.server = {
        host = "127.0.0.1";
        port = 3131;
        data = "/data/server";
        shutdownGrace = 31;
        timeout = 120;
        watchConfig = false;
      };
      config.pinned = [
        "host"
        "port"
        "data"
        "watchConfig"
        "timeout"
        "shutdownGrace"
      ];
      config.models = { inherit models; };
      config.settings.datasets.tokens.prefixes.key = "https://example.org/ns#";
      config.connections = {
        format = 1;
        connections.key = {
          kind = "sqlite";
          path = "/srv/db.sqlite";
        };
      };
      configFiles = [ "/etc/sparkles/datasets.yaml" ];
      secretsKey = "ring-file:/run/keys/ring.json";
      lockConfig = true;
      backup.settings = {
        version = 1;
        credentials.key = {
          source = "file";
          path = "/run/secrets/storage";
        };
        repositories.local = {
          type = "fs";
          path = "/srv/backups/local";
          encryption.keys = [
            {
              label = "live";
              key = {
                source = "env";
                var = "BACKUP_KEY";
              };
            }
          ];
        };
      };
      replication.settings.defaults.wait_seconds = 5;
      auth.configFile = "/run/keys/auth.toml";
      boltBind = "0.0.0.0:7687";
      openFirewall = true;
      gitSyncDatasetRoot.demo = "/srv/git";
      spillDir = "/srv/spill";
      sourceFileRoot = [ "/srv/sources" ];
      textDicts = "/srv/dicts";
      pdfOcrModels = "/srv/ocr";
      pdfiumLib = "/srv/pdfium";
      onnxruntimeLib = "/srv/onnx";
      geoGrids = "/srv/grids";
      geoCrs = "/srv/crs";
      segmentTierConfig = "/etc/sparkles/tier.json";
    };
  };
  unit = (service packaged).serviceConfig;
  external = evaluate {
    services.sparkles = {
      configFile = "/etc/sparkles/config.jsonc";
      secretsKey = "file:/run/keys/key";
      backup.configFile = "/nix/store/x-backup.toml";
      replication.configFile = "/nix/store/x-replication.toml";
      boltBind = "[::1]:7687";
      openFirewall = true;
    };
  };
  evaluateOptions = opts: evaluate { services.sparkles = opts; };
  rejected = map evaluateOptions [
    { secretsKey = "ring-file:/nix/store/key"; }
    { secretsKey = "plaintext"; }
    { settings.datasets.tokens = "private"; }
    {
      config = {
        version = 1;
        auth = "/nix/store/private-auth.toml";
      };
    }
    {
      config = {
        version = 1;
        server.authConfig = "relative";
      };
    }
    {
      config = {
        version = 1;
        settings.defaults.prefixes.key = ./settings-test.nix;
      };
    }
    { replication.settings.defaults.token_file = ./settings-test.nix; }
    { replication.settings.defaults.token_file = "/nix/store/private"; }
    { replication.settings.replica = [ { client_key_file = "relative"; } ]; }
    {
      backup.settings.credentials.lab = {
        source = "file";
        path = ./settings-test.nix;
      };
    }
    {
      backup.settings.credentials.lab = {
        source = "file";
        path = "/nix/store/private";
      };
    }
    {
      backup.settings.repositories.lab.credentials = {
        source = "file";
        path = "/run/../nix/store/private";
      };
    }
    {
      backup.settings.repositories.lab.credentials = {
        source = "file";
        path = "relative";
      };
    }
    { models.settings.providers.key.endpoint = "https://host/api?version=2"; }
    { settings.server.notifications.channels.key.url = "https://host/hook#private"; }
    {
      config = {
        version = 1;
        settings.datasets.tokens.password = "private";
      };
    }
    {
      config = {
        version = 1;
        connections.connections.key.token = "private";
      };
    }
    { replication.settings.defaults.primary = "https://host/path?query=1&AcCeSs_ToKeN=private"; }
    { replication.settings.defaults.primary = "https://host/path?api_key=private"; }
    { replication.settings.defaults.primary = "https://host/path?x=1&SESSION_TOKEN=private"; }
    { replication.settings.defaults.primary = "https://host/path?refreshToken=private"; }
    {
      config = {
        version = 1;
        auth.tokens = [ { hash = "private"; } ];
      };
    }
    {
      config = {
        version = 1;
        server.secretsKey = "private";
      };
    }
    {
      config = {
        version = 1;
        models.providers.bad.apiKey = "private";
      };
    }
    {
      config = {
        version = 1;
        server.data = "/other";
      };
    }
    {
      backup.settings.repositories.bad.encryption.keys = [
        {
          label = "bad";
          key = "private";
        }
      ];
    }
    { backup.settings.repositories.bad.credentials = "private"; }
    { replication.settings.defaults.primary = "https://user:private@host"; }
    {
      config = {
        version = 1;
        connections.connections.a = {
          kind = "s3";
          auth = "private";
        };
      };
    }
    {
      backup.settings.repositories.bad.encryption.keys = [
        {
          label = "bad";
          key = {
            source = "env";
            var = "NAME";
            value = "private";
          };
        }
      ];
    }
    { replication.settings.replica = [ { token = "private"; } ]; }
    { settings.server.notifications.channels.bad.password = "private"; }
    { boltBind = "0.0.0.0:7687"; }
    {
      gitSyncRoot = "/srv/git";
      gitSyncDatasetRoot.demo = "/srv/demo";
    }
    {
      backup.settings.version = 1;
      backup.configFile = "/etc/backup.toml";
    }
    {
      config.version = 1;
      configFile = "/etc/config.json";
    }
  ];
  invalidNames = map (name: evaluate { services.sparkles.settings.datasets.${name} = { }; }) [
    "ui"
    "."
    ".."
    "bad/name"
  ];

  # a wrong value fails the build of the settings file, and so of the system
  refused =
    name: extra:
    let
      check = pkgs.testers.testBuildFailure (settingsSource (evaluate extra));
    in
    pkgs.runCommand "sparkles-settings-refused-${name}" { } ''
      grep -q 'settings file' ${check}/testBuildFailure.log
      cp ${check}/testBuildFailure.log $out
    '';
  refusals = {
    send = refused "send" { services.sparkles.settings.defaults.assistant.send = "everything"; };
    kind = refused "kind" { services.sparkles.settings.datasets.demo.nosuchkind = { }; };
    endpoint = refused "endpoint" {
      services.sparkles.settings.datasets.demo.assistant.endpoint = "https://example.org";
    };
    lock = refused "lock" { services.sparkles.settings.defaults.locked = [ "" ]; };
    # a prefix name that is not a PN_PREFIX, and a relative prefix IRI (spec C20)
    prefixName = refused "prefix-name" {
      services.sparkles.settings.defaults.prefixes."bad name" = "https://kclj.io/";
    };
    prefixIri = refused "prefix-iri" {
      services.sparkles.settings.defaults.prefixes.kclj = "kclj.io/sparkles/";
    };
    # with model settings, a provider the model configuration lacks is refused too
    provider = refused "provider" {
      services.sparkles = {
        models.settings = models;
        settings.defaults.assistant.sendByProvider.nosuch = "schema";
      };
    };
    # a server lock whose path names no field of the models kind
    serverLock = refused "server-lock" {
      services.sparkles = {
        models.settings = models;
        settings.server.locked = [ "models.providers.claude.endpont" ];
      };
    };
  };
  # without model settings, the check does not know the providers and accepts it
  unchecked = evaluate {
    services.sparkles.settings.defaults.assistant.sendByProvider.nosuch = "schema";
  };

  fixture = pkgs.writeText "sparkles-settings-test.json" (
    builtins.toJSON {
      inherit settings;
      source = settingsSource configured;
      models = configured.environment.etc."sparkles/models.json".source;
      merged = settingsSource merged;
      plain = settingsSource plain;
      unchecked = settingsSource unchecked;
      command = (service configured).serviceConfig.ExecStart;
      plainCommand = (service plain).serviceConfig.ExecStart;
      credentials = (service configured).serviceConfig.LoadCredential;
      plainCredentials = (service plain).serviceConfig.LoadCredential;
      reload = (service configured).serviceConfig.ExecReload;
      plainReload = (service plain).serviceConfig.ExecReload;
      triggers = map toString (service configured).reloadTriggers;
      plainTriggers = map toString (service plain).reloadTriggers;
      paths = builtins.attrNames configured.systemd.tmpfiles.settings."10-sparkles";
      refusals = builtins.attrValues refusals;
    }
  );
in
assert failures configured == [ ];
assert failures merged == [ ];
assert failures plain == [ ];
assert failures packaged == [ ];
assert failures external == [ ];
assert builtins.all (config: failures config != [ ]) (
  rejected ++ map evaluateOptions (import ./rejected-url-configs.nix)
);
assert !(packaged.environment.etc ? "sparkles/settings.json");
assert !pkgs.lib.hasInfix "--settings" unit.ExecStart;
assert builtins.length (service packaged).reloadTriggers == 2;
assert unit.TimeoutStopSec == 46;
assert packaged.services.sparkles.nginx.proxyTimeout == 150;
assert builtins.elem 3131 packaged.networking.firewall.allowedTCPPorts;
assert builtins.all (flag: !pkgs.lib.hasInfix flag unit.ExecStart) [
  "--port "
  "--host "
  "--data-dir "
  "--timeout "
  "--shutdown-grace "
  "--watch-config"
];
assert builtins.all (flag: !pkgs.lib.hasInfix flag (service external).serviceConfig.ExecStart) [
  "--timeout "
  "--shutdown-grace "
  "--watch-config"
];
assert builtins.elem 7687 packaged.networking.firewall.allowedTCPPorts;
assert !builtins.elem 7687 external.networking.firewall.allowedTCPPorts;
assert builtins.all (path: builtins.elem path unit.ReadWritePaths) [
  "/srv/git"
  "/srv/spill"
];
assert builtins.all (path: builtins.elem path unit.ReadOnlyPaths) [
  "/srv/sources"
  "/srv/dicts"
  "/srv/ocr"
  "/srv/pdfium"
  "/srv/onnx"
  "/srv/grids"
  "/srv/crs"
  "/etc/sparkles/tier.json"
];
assert builtins.all (arg: pkgs.lib.hasInfix arg unit.ExecStart) [
  "--config /nix/store/"
  "--config /etc/sparkles/datasets.yaml"
  "--lock-config"
  "--secrets-key ring-file:/run/keys/ring.json"
  "--bolt-bind 0.0.0.0:7687"
  "--backup-config /etc/sparkles/backup.toml"
  "--replication-config /etc/sparkles/replication.toml"
];
assert builtins.all (config: failures config != [ ]) invalidNames;
assert failures storeKey != [ ];
assert (service configured).restartTriggers == [ ];
assert (service plain).restartTriggers == [ ];
assert (service configured).preStart == "";
pkgs.runCommand "sparkles-settings-test"
  {
    nativeBuildInputs = [
      pkgs.python3
      pkgs.shellcheck
    ];
  }
  ''
    ${pkgs.lib.getExe sparkles} serve --dry-run --replication-config ${
      packaged.environment.etc."sparkles/replication.toml".source
    } >/dev/null
    python3 - ${fixture} <<'PY'
    import json
    import pathlib
    import shlex
    import subprocess
    import sys

    fixture = json.loads(pathlib.Path(sys.argv[1]).read_text())

    def read(path):
        return json.loads(pathlib.Path(path).read_text())

    assert read(fixture["source"]) == fixture["settings"]
    assert read(fixture["plain"]) == {}
    assert read(fixture["unchecked"]) == {
        "defaults": {"assistant": {"sendByProvider": {"nosuch": "schema"}}}
    }
    assert sorted(read(fixture["merged"])["defaults"]["locked"]) == [
        "assistant.enabled", "assistant.send"
    ]

    def values(command, flag):
        args = shlex.split(command)
        return [args[i + 1] for i, arg in enumerate(args) if arg == flag]

    # the flag names the /etc path, so a change of the settings leaves ExecStart alone
    for command in (fixture["command"], fixture["plainCommand"]):
        assert values(command, "--settings") == ["/etc/sparkles/settings.json"], command
    assert values(fixture["command"], "--model-config") == ["/etc/sparkles/models.json"]
    # the secrets key is a systemd credential, named by the flag
    assert values(fixture["command"], "--secrets-key") == ["credential:secrets-key"]
    assert fixture["credentials"] == ["secrets-key:/run/secrets/sparkles-secrets-key"]
    assert values(fixture["plainCommand"], "--secrets-key") == []
    assert fixture["plainCredentials"] == []
    assert fixture["triggers"] == [fixture["source"], fixture["models"]], fixture["triggers"]
    assert fixture["plainTriggers"] == [fixture["plain"]], fixture["plainTriggers"]
    # the module no longer writes into dataset directories
    assert all("/databases/" not in path for path in fixture["paths"]), fixture["paths"]

    # SIGHUP is always handled: the reload waits for the server to catch it
    for reload in (fixture["reload"], fixture["plainReload"]):
        script, arg = reload.split()
        assert arg == "$MAINPID", reload
        subprocess.run(["shellcheck", script], check=True)
    PY
    for log in ${toString (builtins.attrValues refusals)}; do
      echo "== $log"; cat "$log"
    done
    touch "$out"
  ''
