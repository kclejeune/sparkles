//! The watch routes of `/api/v1/server/watches` (spec U12, item 619).

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    let iri = || string().desc("An absolute IRI.");
    put_obj! { put, "WatchCreate", "A new watch.", "watches" => {
        *"dataset": string(),
        "branch": string() => "The branch, `main` when absent.",
        "graph": string() => "The graph's IRI. Absent, or `default`, names the default graph.",
        *"entity": iri(),
        "scope": string_enum(&["entity", "subtree", "inferred"]) => "`entity` matches commits that name the entity, and `subtree` also those that name a class, property or concept below it in the asserted hierarchy. `inferred` adds what the kept classification of the graph places below it. The default is `entity`.",
        "depth": int_range(1, 1000) => "For the `subtree` and `inferred` scopes, the most levels below the entity that count.",
        "mailOwn": boolean() => "Also mail the matches of the caller's own commits. A new watch does not when it is absent, and a watch that exists keeps what it has.",
    }};
    put_obj! { put, "Watch", "A watch of the caller's.", "watches" => {
        *"id": string(),
        *"dataset": string(),
        *"branch": string() => "The branch's current name. A renamed branch keeps its watches.",
        "graph": string() => "The graph's IRI, absent for the default graph.",
        *"entity": iri(),
        *"scope": string_enum(&["entity", "subtree", "inferred"]),
        "depth": int(),
        *"mailOwn": boolean() => "Matches of the caller's own commits are mailed too.",
        *"created": string(),
        *"since": int() => "The head when the watch was made. Only later commits match.",
        *"seen": int() => "The last commit marked as read.",
        *"unread": int() => "The matched commits after `seen`.",
        "latest": int() => "The newest matched commit.",
        *"overflow": boolean() => "Older matches were dropped, since a watch keeps 200.",
        *"truncated": boolean() => "The graph's hierarchy is too large to follow, so its edges are left out. A `subtree` watch then matches only the entity, and an `inferred` one also matches what the kept classification places below it.",
    }};
    put_obj! { put, "WatchList", "The caller's watches on graphs it can read now.", "watches" => {
        *"watches": sref_array("Watch"),
        *"unread": int() => "The unread matches of every watch listed.",
        *"mail": obj_schema! {
            *"channels": boolean() => "Whether notifications are on and an email channel carries watches.",
            "address": string() => "The caller's verified address that matches are mailed to.",
            "why": string() => "Why matches are not mailed to the caller.",
        } => "Whether the caller's matches are also mailed, and where.",
    }};
    put_obj! { put, "WatchMatch", "A commit a watch matched.", "watches" => {
        *"commit": int(),
        *"time": string(),
        "author": string(),
        "members": strings() => "The watched IRIs the commit's changes named, at most 20 in IRI order.",
        *"count": int() => "How many watched IRIs the commit's changes named.",
        "summary": boolean() => "The commit named more IRIs than the `largeCommit` bound, so it is one entry without members.",
        "partial": boolean() => "An ancestor walk stopped at the `maxAncestors` bound, so members may be missing.",
        *"exact": boolean() => "`false` when the commit's changes were not listed, such as a bulk load, or when the kept classification of an `inferred` watch could not be read. Without members it may or may not change what is watched, and with them it may change more.",
        "own": boolean() => "The caller made the commit.",
        "inferred": boolean() => "Some of the members are below the entity in the kept classification alone.",
        *"unread": boolean(),
    }};
    put_obj! { put, "WatchMatches", "A page of a watch's matched commits, newest first.", "watches" => {
        *"watch": sref("Watch"),
        *"matches": sref_array("WatchMatch"),
        *"more": boolean(),
    }};
    put_obj! { put, "WatchSeen", "The last commit to mark as read.", "watches" => {
        *"commit": int(),
    }};
}
