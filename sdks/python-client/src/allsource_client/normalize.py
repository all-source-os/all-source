"""Event-type normalization to AllSource's `lowercase.dot.separated` convention."""

from __future__ import annotations


def normalize_event_type(event_type: str) -> str:
    """Normalize `event_type`; `ingest` and `ingest_batch` apply this to every event.

    - PascalCase: `VerificationCreated` -> `verification.created`
    - camelCase: `userCreated` -> `user.created`
    - snake_case and SCREAMING_SNAKE: `USER_CREATED` -> `user.created`
    - kebab-case: `user-created` -> `user.created`
    - acronyms: `APIKeyCreated` -> `api.key.created`
    - dotted: lowercased only, `Auth.User.Created` -> `auth.user.created`
    """
    if "." in event_type:
        return event_type.lower()
    if "_" in event_type or "-" in event_type:
        return event_type.replace("-", ".").replace("_", ".").lower()
    out = []
    for i, char in enumerate(event_type):
        if i > 0 and char.isupper():
            prev = event_type[i - 1]
            next_lower = i + 1 < len(event_type) and event_type[i + 1].islower()
            if prev.islower() or (prev.isupper() and next_lower):
                out.append(".")
        out.append(char.lower())
    return "".join(out)
