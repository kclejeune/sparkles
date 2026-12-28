# Shared module inputs. Each URL must independently prevent JSON generation.
let
  distribution = url: {
    sources.resources = [ { versions = [ { distributions = [ { inherit url; } ]; } ]; } ];
  };
in
map
  (config: {
    config = {
      version = 1;
    }
    // config;
  })
  [
    { settings.server.notifications.baseUrl = "https://host/app?session_token=DUMMY"; }
    { settings.server.notifications.channels.phone.server = "https://host/ntfy?refresh_token=DUMMY"; }
    (distribution "https://host/data?session_token=DUMMY")
    # The runtime rejects even an unrecognized query or a fragment on these fields.
    { settings.server.notifications.baseUrl = "https://host/app?view=1"; }
    { settings.server.notifications.channels.phone.server = "https://host/ntfy#topic"; }
    (distribution "https://host/data?version=1")
  ]
