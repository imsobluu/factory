"""Match local identity evidence to Factory's OAuth connection summaries.

A profile selector and a per-session match are independent. The coordinator
can therefore apply a new manual choice immediately, without another upload.
"""
from __future__ import annotations

import hashlib
from collections import defaultdict

if __package__:
    from . import t3_usage_identity as identity, t3_usage_profiles as profiles
else:
    import t3_usage_identity as identity, t3_usage_profiles as profiles


def _digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def _match(provider, account, keys):
    """Compare only like providers. Never break a tie by name or list order."""
    account_id = (account.get("account_id") or "").strip()
    email = (account.get("email") or "").strip().lower()
    if not account_id and not email:
        return {"kind": "none"}
    candidates = set()
    if account_id:
        fingerprint = "acct_" + _digest(provider + ":" + account_id)[:12]
        display = _digest(account_id)
        candidates = {i for i, k in keys.items() if k.get("fingerprint") == fingerprint
                      or k.get("display_hash") == display}
    if email:
        display = _digest(email)
        emails = {i for i, k in keys.items() if k.get("display_hash") == display}
        if candidates and emails and not candidates.intersection(emails):
            return {"kind": "ambiguous"}
        candidates = candidates.intersection(emails) if candidates and emails else candidates or emails
    if len(candidates) != 1:
        return {"kind": "ambiguous" if candidates else "unmatched"}
    match = candidates.pop()
    return {"kind": "identity", "instance_id": match, "version": keys[match]["version"]}


class Inventory:
    def __init__(self, state, roots, instances, identity_keys, *, offline_status=False):
        self.profiles = {}
        self.sessions = {}
        keys = defaultdict(dict)
        for item in identity_keys:
            instance = item["id"]
            if instance not in instances or instance in keys[instances[instance]]:
                raise ValueError("Invalid connection metadata")
            keys[instances[instance]][instance] = item
        for root, profile in profiles.discover_profiles(state, roots).items():
            provider, path = root
            account, sessions = {}, {}
            if profile["configured"] and profile.get("identity_safe", True):
                if provider == "codex":
                    sessions = identity.codex_sessions(path)
                    creators = set(sessions.values())
                    if len(creators) == 1:
                        account = {"account_id": next(iter(creators))}
                    elif creators:
                        account = {"shared": True}
                elif offline_status and not profile["shared"]:
                    account = identity.local_identity(provider, path)
            shared = profile["shared"] or bool(account.get("shared"))
            match = _match(provider, {} if shared else account, keys[provider])
            # Explicit allowlist. Raw paths, creator IDs and email addresses
            # never enter the serialized inventory, usage events or logs.
            self.profiles[root] = dict(
                profile_id=profile["profile_id"], provider=provider, name=profile["name"],
                configured=profile["configured"], shared=shared, session_matching=bool(sessions),
                detection=match,
            )
            resolved = {}
            for session, creator in sessions.items():
                if creator not in resolved:
                    resolved[creator] = _match(provider, {"account_id": creator}, keys[provider])
                hit = resolved[creator]
                if hit["kind"] == "identity":
                    self.sessions[root, session] = (hit["instance_id"], hit["version"])

    def annotate(self, root, row):
        row["profile_id"] = self.profiles[root]["profile_id"]
        row["instance_id"] = None
        owner = self.sessions.get((root, row["session_id"]))
        if owner is not None:
            row["instance_id"], row["session_version"] = owner

    def payload(self, source, bindings):
        return dict(source=source, profiles=list(self.profiles.values()),
                    bindings={self.profiles[root]["profile_id"]: i for root, i in bindings.items()})

    def destinations(self, source, instances, mappings, bindings, *, preview):
        """Use the coordinator's effective decisions for Factory → T3.

        Never choose another connection's bound profile as an export fallback.
        A shared automatic folder can still receive the provider's other rows.
        """
        effective = {m["profile_id"]: m for m in mappings if m["source"] == source and m["active"]}
        override = set(bindings.values())
        result, fallback = {}, defaultdict(list)
        for root, p in self.profiles.items():
            provider = root[0]
            m = effective.get(p["profile_id"])
            if m is None:
                if not preview:
                    raise ValueError("Missing usage mapping")
                m = dict(provider=provider, instance_id=p["detection"].get("instance_id"), mode="auto")
            if m["provider"] != provider:
                raise ValueError("Usage profile provider changed")
            chosen = m["instance_id"]
            if root in bindings:
                chosen = bindings[root]
            elif chosen in override:
                continue
            if chosen is not None:
                if instances.get(chosen) != provider or (chosen in result and not preview):
                    raise ValueError("Conflicting usage profile assignments")
                result[chosen] = root
            elif (m["mode"] == "auto" and p["configured"] and p["shared"]
                  and m.get("reason", "shared") == "shared"):
                # An unverified or conflicting single-user profile is never
                # a catch-all for other accounts. Only use a unique shared root.
                fallback[provider].append(root)
        for instance, provider in instances.items():
            if len(fallback[provider]) == 1:
                result.setdefault(instance, fallback[provider][0])
        return result
