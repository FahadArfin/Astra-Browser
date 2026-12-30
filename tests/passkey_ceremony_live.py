"""Verify a discoverable passkey round trip in a disposable Astra/WebView2 profile.

Requires the benchmark's Python websockets package and test-only python-fido2 2.3.
The authenticator is virtual. Reports contain only outcomes and runtime identity.
"""

import argparse
from hashlib import file_digest
from http.client import HTTPException
import json
from pathlib import Path
from secrets import token_bytes
import sys
from urllib.parse import urlsplit
from uuid import uuid4

from isolated_desktop import run_on_desktop

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from benchmarks.runner import (  # noqa: E402
    Browser, Fixtures, Job, Protocol, Unsupported, Windows, browser_command,
    debug_port, disposable_profile, remove_profile, verify_profile_policy, wait_for,
)


class CeremonyFailure(RuntimeError):
    """A safe, fixed description of a fixture check that failed."""


def check(condition, message):
    if not condition:
        raise CeremonyFailure(message)


def ceremony(protocol, url, report):
    from fido2.server import Fido2Server, reject_cross_origin
    from fido2.webauthn import (
        AuthenticationResponse, PublicKeyCredentialRpEntity, PublicKeyCredentialUserEntity,
        RegistrationResponse,
    )

    report["phase"] = "owned_loopback_target"
    tab = wait_for(
        lambda: next((key for key, page in protocol.tabs().items() if page == url), None),
        10,
        0.1,
    )
    check(tab, "The exact loopback fixture tab did not appear")
    session = protocol.rpc("Target.attachToTarget", {"targetId": tab, "flatten": True})["sessionId"]
    page_guard = (
        f"location.href === {json.dumps(url)} && window.top === window && window.isSecureContext"
    )

    def call(method, params=None):
        check(protocol.is_owned(), "The debugging endpoint changed ownership")
        try:
            return protocol.rpc(method, params, session)
        except Unsupported:
            report.setdefault("unsupported_method", method)
            raise

    def evaluate(expression, gesture=False):
        result = call("Runtime.evaluate", {
            "expression": expression, "awaitPromise": True, "returnByValue": True,
            "userGesture": gesture, "silent": True,
        })
        check("exceptionDetails" not in result, "The WebAuthn page script threw an exception")
        return result.get("result", {}).get("value")

    # The target URL appears before its first document commits in WebView2.
    # Wait for the exact document, including the secure-context check, before
    # attaching a virtual authenticator or enabling credential operations.
    def committed_fixture():
        observed = evaluate(f"""({{
            sameUrl: location.href === {json.dumps(url)},
            topLevel: window.top === window,
            secure: window.isSecureContext,
            ready: document.readyState !== 'loading',
            html: document.contentType === 'text/html'
        }})""")
        report["document"] = observed
        return isinstance(observed, dict) and all(
            observed.get(k) is True for k in ("sameUrl", "topLevel", "secure", "ready", "html")
        )

    check(wait_for(committed_fixture, 5, 0.1), "The fixture is outside its secure top-level context")
    check(evaluate("typeof PublicKeyCredential === 'function' && "
                   "typeof PublicKeyCredential.parseCreationOptionsFromJSON === 'function' && "
                   "typeof PublicKeyCredential.parseRequestOptionsFromJSON === 'function' && "
                   "typeof PublicKeyCredential.prototype.toJSON === 'function'") is True,
          "This WebView2 runtime does not expose the fixture's WebAuthn JSON APIs")
    report["secure_context"] = True

    def page_credential(options, create=False, cancel=False, conditional=False):
        method = "create" if create else "get"
        parse = "parseCreationOptionsFromJSON" if create else "parseRequestOptionsFromJSON"
        public_options = dict(options)["publicKey"]
        if conditional:
            # Exercise the optional PRF input used by some conditional flows.
            # Never export an extension result or credential to the report.
            from fido2.utils import websafe_encode
            public_options["extensions"] = {"prf": {"eval": {"first": websafe_encode(token_bytes(32))}}}
        public_key = json.dumps(public_options)
        signal = "AbortSignal.abort()" if cancel else "AbortSignal.timeout(3000)"
        mediation = "mediation: 'conditional'," if conditional else ""
        raw = evaluate(f"""(async () => {{
            if (!({page_guard})) return null;
            const publicKey = PublicKeyCredential.{parse}({public_key});
            try {{
                const credential = await navigator.credentials.{method}({{
                    {mediation} publicKey, signal: {signal}
                }});
                return {{credential: credential?.toJSON()}};
            }} catch (error) {{
                return {{error: error.name}};
            }}
        }})()""", gesture=True)
        check(isinstance(raw, dict), "The fixture lost its secure document during WebAuthn")
        if cancel:
            check(raw.get("error") == "AbortError", "The cancelled request did not return AbortError")
            return None
        if not isinstance(raw.get("credential"), dict):
            errors = {"NotAllowedError", "NotSupportedError", "InvalidStateError",
                      "SecurityError", "TimeoutError", "AbortError"}
            if raw.get("error") in errors:
                report["webauthn_error"] = raw["error"]
            raise CeremonyFailure("The WebAuthn request returned no credential")
        return raw["credential"]

    origin = f"http://{urlsplit(url).netloc}"
    server = Fido2Server(
        PublicKeyCredentialRpEntity(id="localhost", name="Astra loopback test"),
        verify_origin=lambda value: value == origin,
        verify_top_origin=reject_cross_origin,
        timeout=3000,
    )
    user = PublicKeyCredentialUserEntity(
        id=token_bytes(32), name="test-user", display_name="Astra loopback test user",
    )
    report["phase"] = "virtual_authenticator"
    # Focus emulation keeps the inactive test desktop from requiring global input.
    call("Emulation.setFocusEmulationEnabled", {"enabled": True})
    call("WebAuthn.enable", {"enableUI": False})
    authenticator = None
    try:
        authenticator = call("WebAuthn.addVirtualAuthenticator", {"options": {
            "protocol": "ctap2", "transport": "internal", "hasResidentKey": True,
            "hasUserVerification": True, "automaticPresenceSimulation": True,
            "isUserVerified": True,
        }})["authenticatorId"]
        check(authenticator, "WebView2 did not create the virtual authenticator")
        report["virtual_authenticator"] = "ctap2/internal"

        report["phase"] = "registration"
        options, state = server.register_begin(
            user, resident_key_requirement="required", user_verification="required",
            authenticator_attachment="platform",
        )
        registration = RegistrationResponse.from_dict(page_credential(options, create=True))
        credential = server.register_complete(state, registration).credential_data
        check(credential and credential.credential_id == registration.raw_id,
              "The verified registration did not contain the returned credential")
        report["registration_verified"] = True

        # Exercise the same transition as a sign-in form offering passkey
        # autofill, then cancelling it in favor of its explicit sign-in button.
        report["phase"] = "conditional_to_explicit"
        pending, _ = server.authenticate_begin(user_verification="required")
        request = json.dumps(dict(pending)["publicKey"])
        call("WebAuthn.setAutomaticPresenceSimulation", {
            "authenticatorId": authenticator, "enabled": False,
        })
        outcome = evaluate(f"""(async () => {{
            if (!({page_guard})) return null;
            if (!await PublicKeyCredential.isConditionalMediationAvailable?.()) return 'unsupported';
            const field = document.createElement('input');
            field.autocomplete = 'username webauthn';
            document.body.append(field);
            const controller = new AbortController();
            try {{
                const publicKey = PublicKeyCredential.parseRequestOptionsFromJSON({request});
                const result = navigator.credentials.get({{
                    publicKey, mediation: 'conditional', signal: controller.signal
                }});
                const timer = setTimeout(() => controller.abort(), 120);
                try {{
                    await result;
                    return 'unexpected-selection';
                }} finally {{ clearTimeout(timer); }}
            }} catch (error) {{
                return controller.signal.aborted ? error.name : 'early-failure';
            }} finally {{ field.remove(); }}
        }})()""")
        call("WebAuthn.setAutomaticPresenceSimulation", {
            "authenticatorId": authenticator, "enabled": True,
        })
        check(outcome in ('AbortError', 'unsupported'), "Passkey autofill did not cancel cleanly")
        report["conditional_autofill"] = 'cancelled' if outcome == 'AbortError' else 'unsupported'

        if outcome == 'AbortError':
            report["phase"] = "conditional_sign_in"
            check(evaluate("""(() => {
                const field = document.createElement('input');
                field.id = 'identifierId';
                field.autocomplete = 'username webauthn';
                document.body.append(field);
                field.focus();
                return field.autocomplete === 'username webauthn';
            })()""") is True, "Passkey autofill hint was removed")
            conditional_options, conditional_state = server.authenticate_begin(
                user_verification="required")
            selected = AuthenticationResponse.from_dict(
                page_credential(conditional_options, conditional=True))
            check(selected.response.user_handle == user.id, "Autofill returned a different test user")
            server.authenticate_complete(conditional_state, [credential], selected)
            report["conditional_assertion_verified"] = True

        report["phase"] = "assertion"
        # Omit an allowlist so the authenticator must discover the test identity.
        options, state = server.authenticate_begin(user_verification="required")
        assertion = AuthenticationResponse.from_dict(page_credential(options))
        check(assertion.response.user_handle == user.id, "The discoverable user handle did not match")
        server.authenticate_complete(state, [credential], assertion)
        report["discoverable_assertion_verified"] = True

        report["phase"] = "fresh_challenge_and_cancel"
        fresh_options, fresh_state = server.authenticate_begin(user_verification="required")
        try:
            server.authenticate_complete(fresh_state, [credential], assertion)
        except ValueError as error:
            check(str(error) == "Wrong challenge in response.",
                  "The previously verified assertion was rejected for an unexpected reason")
        else:
            raise CeremonyFailure("The relying party accepted the assertion for a different challenge")
        report["different_challenge_rejected"] = True
        page_credential(fresh_options, cancel=True)
        report["cancelled_assertion_rejected"] = True
    finally:
        try:
            if authenticator:
                call("WebAuthn.removeVirtualAuthenticator", {"authenticatorId": authenticator})
                report["virtual_authenticator_removed"] = True
        finally:
            call("WebAuthn.disable")
    report["phase"] = "completed"


def run(browser, desktop, report):
    from websockets.exceptions import WebSocketException

    profile = None
    try:
        report["phase"] = "disposable_profile"
        verify_profile_policy(browser)
        profile = disposable_profile()
        with Fixtures() as fixtures:
            url = fixtures.add(uuid4().hex, 0, "blank").replace("127.0.0.1", "localhost", 1)
            port = debug_port()
            argv, env = browser_command(browser, profile, [url], "fresh", port)
            if browser.name == "Edge":
                argv.insert(1, "--headless=new")
            report["phase"] = "debug_connection"
            with Job(Windows(), argv, env, desktop=desktop) as job:
                protocol = None
                try:
                    protocol = Protocol(job, browser.name, port, 10)
                    report["engine"] = protocol.json("/json/version").get("Browser")
                    ceremony(protocol, url, report)
                finally:
                    try:
                        if protocol:
                            try:
                                if browser.name == "Edge":
                                    protocol.rpc("Browser.close")
                            finally:
                                protocol.close()
                    finally:
                        report["graceful_shutdown"] = (
                            bool(wait_for(lambda: not job.pids(), 3, 0.05))
                            if browser.name == "Edge" else job.graceful_exit(browser.name, 5)
                        )
    except CeremonyFailure as error:
        report["failure"] = str(error)
    except (HTTPException, KeyError, OSError, RuntimeError, TypeError, ValueError, WebSocketException) as error:
        report["error_type"] = type(error).__name__
    finally:
        if profile is not None:
            try:
                report["profile_removed"] = remove_profile(profile)
            except (OSError, RuntimeError):
                report["profile_removed"] = False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--headless-edge", action="store_true",
                        help="Run a reference check using a disposable headless msedge.exe")
    parser.add_argument("--out", required=True, type=Path, help="New report directory")
    args = parser.parse_args()
    executable = args.exe.resolve()
    name = "Edge" if args.headless_edge else "Astra"
    expected = "msedge.exe" if args.headless_edge else "astra.exe"
    if sys.platform != "win32" or executable.name.lower() != expected or not executable.is_file():
        parser.error(f"Provide an existing {expected} on Windows")
    try:
        from fido2.server import reject_cross_origin  # noqa: F401
        from websockets.sync.client import connect  # noqa: F401
    except ImportError:
        parser.error("Install the optional test dependencies fido2==2.3.0 and websockets>=15,<17")
    args.out.mkdir(parents=True, exist_ok=False)
    with executable.open("rb") as file:
        report = {"sha256": file_digest(file, "sha256").hexdigest(), "phase": "isolated_desktop"}
    try:
        browser = Browser(name, executable, "")
        report["browser"] = name
        if args.headless_edge:
            run(browser, None, report)
        else:
            run_on_desktop(lambda desktop: run(browser, desktop, report))
    except OSError as error:
        report["error_type"] = type(error).__name__
    report["passed"] = (
        report.get("phase") == "completed"
        and report.get("profile_removed") is True
        and "error_type" not in report
        and "failure" not in report
    )
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Passkey ceremony: {'passed' if report['passed'] else 'failed'}")
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
