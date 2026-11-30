"""Fetch the OpenAI API key from 1Password, at call time.

Shared by [`second_opinion.py`](second_opinion.py) (text) and
[`generate_image.py`](generate_image.py) (images) so the credential path exists
in exactly one place. Stdlib only — nothing is installed into the ``vle``
environment, and the key is never written to disk, echoed, or put in an
environment variable that outlives the subprocess that needs it.

**Where the key lives is not in this file.** This repository is public, and a
1Password reference (``op://vault/item/field``) names a vault and an item even
though it reveals no secret. So the reference — and the optional keychain entry
holding a service-account token — are *operator settings*, read from:

1. environment variables, if set; otherwise
2. ``scripts/_openai_key.local`` — a git-ignored ``KEY=value`` file, one
   setting per line, ``#`` for comments.

=========================  ====================================================
Setting                    Meaning
=========================  ====================================================
``VLE_OPENAI_OP_REF``      Required. ``op://<vault>/<item>/<field>``
``VLE_OP_KEYCHAIN_ACCOUNT``  Optional. macOS keychain account (``security -a``)
``VLE_OP_KEYCHAIN_SERVICE``  Optional. macOS keychain service (``security -s``)
=========================  ====================================================

Example ``scripts/_openai_key.local`` (placeholders — use your own)::

    VLE_OPENAI_OP_REF=op://Location/Of/credential
    VLE_OP_KEYCHAIN_ACCOUNT=my-keychain-account
    VLE_OP_KEYCHAIN_SERVICE=my-keychain-service

Not a package: `scripts/` has no ``__init__.py``, so importers add this
directory to ``sys.path`` themselves::

    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from _openai_key import read_key

That works regardless of the caller's working directory, which matters because
these scripts are documented as being run from the repo root.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

#: Git-ignored operator settings, next to this file (see the module docstring).
LOCAL_SETTINGS = Path(__file__).resolve().parent / "_openai_key.local"


def _settings() -> dict[str, str]:
    """Operator settings: the local file, overridden by environment variables.

    The file format is deliberately trivial (``KEY=value`` lines) so that it
    needs no parser dependency. Blank lines and ``#`` comments are skipped.
    """
    settings: dict[str, str] = {}
    if LOCAL_SETTINGS.is_file():
        for line in LOCAL_SETTINGS.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            # partition splits on the FIRST "=", so a value may contain "=".
            name, _, value = line.partition("=")
            settings[name.strip()] = value.strip()
    # Environment wins, so a one-off override needs no file edit.
    for name in ("VLE_OPENAI_OP_REF", "VLE_OP_KEYCHAIN_ACCOUNT", "VLE_OP_KEYCHAIN_SERVICE"):
        if os.environ.get(name):
            settings[name] = os.environ[name]
    return settings


def op_env(settings: dict[str, str] | None = None) -> dict[str, str]:
    """Env for `op`, carrying a service-account token if the keychain has one.

    Only attempted when both keychain settings are present. The token is
    injected per-subprocess rather than exported: a global
    OP_SERVICE_ACCOUNT_TOKEN would reroute every other `op` call on the machine
    through this single-vault identity. The ops_ check means a truncated or
    wrong keychain entry degrades to the desktop app rather than failing hard.
    """
    settings = _settings() if settings is None else settings
    env = os.environ.copy()
    account = settings.get("VLE_OP_KEYCHAIN_ACCOUNT")
    service = settings.get("VLE_OP_KEYCHAIN_SERVICE")
    if "OP_SERVICE_ACCOUNT_TOKEN" not in env and account and service:
        try:
            token = subprocess.run(
                ["security", "find-generic-password", "-a", account, "-s", service, "-w"],
                capture_output=True,
                text=True,
            ).stdout.strip()
        except FileNotFoundError:
            # No `security` binary (not macOS) — fall through to the desktop app.
            token = ""
        if token.startswith("ops_"):
            env["OP_SERVICE_ACCOUNT_TOKEN"] = token
    return env


def read_key() -> str:
    """Fetch the API key from 1Password. Never printed, never persisted."""
    settings = _settings()
    op_ref = settings.get("VLE_OPENAI_OP_REF", "")
    if not op_ref.startswith("op://"):
        sys.exit(
            "No 1Password reference configured. Set VLE_OPENAI_OP_REF "
            "(op://<vault>/<item>/<field>) in the environment or in "
            f"{LOCAL_SETTINGS} — see the docstring of scripts/_openai_key.py"
        )
    try:
        key = subprocess.run(
            ["op", "read", op_ref],
            env=op_env(settings),
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
    except FileNotFoundError:
        sys.exit("`op` (the 1Password CLI) is not on PATH — install it or unlock the app")
    except subprocess.CalledProcessError as exc:
        sys.exit(f"1Password read failed: {exc.stderr.strip()}")
    if not key.startswith("sk-"):
        sys.exit("1Password returned something that is not an API key")
    return key
