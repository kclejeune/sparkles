//! The `notifications` kind that `/api/v1/server/settings/notifications` holds (spec C21 §5),
//! member by member. The web UI builds the form of the Notifications section from these
//! schemas, as it builds the Models section from those of [`super::model_settings`], and
//! uses the same extensions. A channel's members carry `x-sparkles-kinds` with the channel
//! types they apply to, so that a form shows each channel only the members of its type.

use super::*;

/// The durations that the server's parser takes and that are above zero: an optional `+`,
/// a decimal number with an optional exponent, and one unit, with white space around the
/// number and the unit. The white space is what Rust trims, written out because `\s`
/// differs between regex dialects: in a browser it takes U+FEFF and leaves out U+0085.
/// The two alternatives of the number are a whole part with a digit other than 0, and a
/// whole part of zeros or none with such a digit after the point. A pattern cannot
/// express the shortest interval of one minute, which the server checks.
const DURATION: &str = r"^[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*\+?(0*[1-9][0-9]*(\.[0-9]*)?|0*\.0*[1-9][0-9]*)([eE][+-]?[0-9]+)?[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*[smhdwy][\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$";

/// A mail address as the server checks it: printable ASCII with one `@`, a local part of
/// at most 64 characters, and a domain of letters, digits and `-` between dots.
const ADDRESS: &str = r"^[!#-'*+\-./0-9=?A-Z^-~]{1,64}@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*$";

/// An ntfy tag: no comma, which separates tags, and no control character.
const TAG: &str = r"^[^,\u0000-\u001f\u007f-\u009f]+$";

fn address() -> J {
    string().max_len(254).pattern(ADDRESS)
}

fn titled(v: J, title: &str, description: &str) -> J {
    v.title(title).desc(description)
}

fn types(v: J, types: &[&str]) -> J {
    v.extra("x-sparkles-kinds", json!(types))
}

fn unset(v: J, words: &str) -> J {
    v.extra("x-sparkles-unset", words)
}

fn bounded(v: J, min: f64, max: f64) -> J {
    v.min(min).max(max)
}

/// A number of seconds above 0 and at most `max`.
fn seconds(title: &str, description: &str, max: f64) -> J {
    titled(num(), title, description)
        .excl_min(0)
        .max(max)
        .extra("x-sparkles-unit", "seconds")
}

/// An object of these members in this order, of which `required` must be present.
fn ordered(required: &[&str], order: &[&str], props: J) -> J {
    closed(required, props).extra("x-sparkles-order", json!(order))
}

/// A secret reference, `{"secret": NAME}`, whose name the form edits as a secret field.
fn secret_ref(title: &str, description: &str, name_help: &str) -> J {
    let name = titled(string(), title, name_help)
        .pattern("^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$")
        .extra("x-sparkles-secret", true);
    closed_schema! { *"secret": name }
        .title(title)
        .desc(description)
}

pub(super) fn put_all(put: &mut dyn FnMut(&str, J), notify: &crate::NotifySpec) {
    const WEBHOOK: &[&str] = &["webhook"];
    const NTFY: &[&str] = &["ntfy"];
    const EMAIL: &[&str] = &["email"];
    let order = [
        "type",
        "url",
        "urlSecret",
        "signingSecret",
        "server",
        "topic",
        "token",
        "priority",
        "tags",
        "host",
        "port",
        "tls",
        "username",
        "password",
        "from",
        "to",
        "watchers",
    ];
    let props = props! {
        "type": titled(string_enum(&["webhook", "ntfy", "email"]), "Type", "How the channel delivers: a webhook POST, an ntfy publish or an email over SMTP."),
        "url": types(unset(titled(uri(), "URL", "The http or https URL the envelope is posted to. A URL that carries a user name, a password, a query or a fragment is refused, so name such a URL with the URL secret instead. A private address requires --outbound-allow-private."), "the URL secret"), WEBHOOK),
        "urlSecret": types(secret_ref("URL secret", "A secret that holds the whole URL, for a URL that carries a credential, in place of URL.", "The secret that holds the URL. Set either URL or this."), WEBHOOK),
        "signingSecret": types(unset(secret_ref("Signing secret", "A secret that holds the key of the Standard Webhooks signature. Without it, requests are not signed.", "The secret that holds the signing key. A value that starts with whsec_ is decoded from Base64."), "not signed"), WEBHOOK),
        "server": types(titled(uri(), "Server", "The ntfy server's base URL.").default_val(notify.ntfy_sh), NTFY),
        "topic": types(titled(string(), "Topic", "The topic to publish to, 1 to 64 letters, digits, - and _. Anyone who guesses a topic on a public server can read it, so use a token with a reserved topic or a server of your own.").pattern("^[A-Za-z0-9_-]{1,64}$"), NTFY),
        "token": types(unset(secret_ref("Access token", "A secret that holds an ntfy access token, sent as a bearer token.", "The secret that holds the token."), "no token"), NTFY),
        "priority": types(unset(bounded(titled(int(), "Priority", "The ntfy priority from 1 to 5."), 1.0, 5.0), "4 for warnings, 5 for critical events, else 3"), NTFY),
        "tags": types(titled(array(str_len(1, 64).pattern(TAG)).max_items(notify.max_tags), "Tags", "Tags added to the event type's own tag, at most 10 of 1 to 64 characters without commas."), NTFY),
        "host": types(titled(string(), "Host", "The SMTP server's host name or IP address. It passes the outbound policy's host check."), EMAIL),
        "port": types(unset(bounded(titled(int(), "Port", "The SMTP server's port."), 1.0, 65535.0), "587 with STARTTLS, 465 with TLS"), EMAIL),
        "tls": types(titled(string_enum(&["starttls", "tls"]), "TLS", "STARTTLS on the submission port, or TLS from the first byte. A connection without TLS is refused.").default_val("starttls"), EMAIL),
        "username": types(unset(titled(string(), "User name", "The SASL PLAIN user name. It needs a password."), "no authentication"), EMAIL),
        "password": types(unset(secret_ref("Password", "A secret that holds the SMTP password, sent with SASL PLAIN. It needs a user name.", "The secret that holds the password."), "no authentication"), EMAIL),
        "from": types(titled(address(), "From", "The sender's mail address."), EMAIL),
        "to": types(titled(array(address()).max_items(notify.max_recipients), "To", "The recipients' mail addresses for the events the routes send, at most 20. A channel that carries watches may have none, and the routes cannot then name it."), EMAIL),
        "watchers": types(titled(boolean(), "Watchers", "The channel also mails the owners of watches on entities, each at the address that the auth configuration or the identity provider verified, never through the routes.").default_val(false), EMAIL),
    };
    put(
        "NotificationChannelSettings",
        ordered(&["type"], &order, props)
            .title("Channel")
            .doc("One channel of the `notifications` kind. `type` decides the members it takes, and `x-sparkles-kinds` lists the types each member applies to. A credential is always named by a secret reference and never held inline.", "notifications"),
    );

    let delivery = ordered(
        &[],
        &["attempts", "backoffSecs", "maxBackoffSecs", "timeoutSecs"],
        props! {
            "attempts": bounded(titled(int(), "Attempts", "Attempts of one delivery, the first included."), 1.0, 10.0).default_val(5),
            "backoffSecs": seconds("Backoff", "The wait before the second attempt, which doubles for each later one.", 86_400.0).default_val(30),
            "maxBackoffSecs": seconds("Longest backoff", "The longest wait between two attempts, at least the backoff.", 86_400.0).default_val(1800),
            "timeoutSecs": seconds("Timeout", "How long one attempt may take.", 300.0).default_val(10),
        },
    )
    .title("Delivery")
    .desc("The retries and timeout of each delivery.");

    let watches = ordered(
        &[],
        notify.watch_members,
        props! {
            "maxAncestors": bounded(titled(int(), "Ancestors per walk", "The most ancestors one upward walk of a subtree watch visits."), 1.0, 1_000_000.0).default_val(10_000),
            "largeCommit": bounded(titled(int(), "Large commit", "The most members of one watch a commit can name before its match becomes one summary entry."), 1.0, 1_000_000.0).default_val(1_000),
            "identityMaxAgeDays": bounded(titled(int(), "Identity age", "Days after an OIDC or proxy owner's last sign-in after which its watches are told only in the web UI."), 1.0, 3650.0).default_val(30),
            "batchSecs": bounded(titled(int(), "Batch window", "Seconds that gather one owner's matches in one dataset into one message."), 10.0, 86_400.0).default_val(300),
        },
    )
    .title("Watches")
    .desc("The bounds of watches on entities.");

    let settings = ordered(
        &[],
        notify.members,
        props! {
            "enabled": titled(boolean(), "Enabled", "Deliver events to the channels the routes name. A test send works either way.").default_val(false),
            "server": unset(titled(string(), "Server name", "The server's name in each notification.").max_len(200), "the host name"),
            "baseUrl": unset(titled(uri(), "Base URL", "The URL the web UI is reached at, which makes the links in notifications absolute."), "relative links"),
            "repeatEvery": titled(string(), "Repeat every", "The shortest time between two notifications about one lasting condition, as a duration of at least 1m such as 12h or 1d.").pattern(DURATION).default_val("1d"),
            "channels": map_of(sref("NotificationChannelSettings"))
                .title("Channels")
                .max_props(notify.max_channels)
                .desc("Channels by name, at most 32. Names can contain only letters, digits and the characters _ - .")
                .extra("propertyNames", json!({ "pattern": "^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$" })),
            "routes": map_of(titled(strings(), "Channels", "The channels this route sends to."))
                .title("Routes")
                .desc("The channels each event type goes to. A key is an event type, a prefix ending in .* or *, and an event goes to the union of the channels of every key that matches it. Each route is one field.")
                .extra("propertyNames", json!({ "pattern": "^(\\*|[a-z0-9-]+(\\.[a-z0-9-]+)*(\\.\\*)?)$" })),
            "delivery": delivery,
            "watches": watches,
        },
    )
    .title("Notification configuration");
    put(
        "NotificationsSettings",
        settings.doc("The `notifications` kind of `/api/v1/server/settings/notifications` and of the settings file's `server.notifications`: whether events are delivered, the channels, the routes from event types to channels, the repeat interval and the retries. The web UI builds its form from this schema.", "notifications"),
    );
}
