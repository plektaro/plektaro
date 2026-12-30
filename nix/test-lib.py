# SPDX-License-Identifier: AGPL-3.0-or-later
# Part of the test scripts of test-login.nix, test-together.nix and test-uflosc.nix: `login` is the machine with kernoid.
import re

SECRET = "0123456789abcdef" * 4


def kernoid(command, given=""):
    return login.succeed(f"printf %s '{given}' | kernoid-admin {command}")


def id_in(text):
    found = re.search(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", text)
    assert found, text
    return found.group()


def the_tenant():
    login.wait_until_succeeds("test -s /var/lib/kernoid/bootstrap")
    return id_in(kernoid(f"tenant list {id_in(kernoid('instance list'))}"))


def account(tenant, handle):
    """The account of a person, made if it is not there, with the password the browser knows."""
    address = f"{handle}@example.org"
    line = next((l for l in kernoid(f"account list {tenant}").splitlines() if address in l), None)
    found = id_in(line or kernoid(f"account add {tenant} {address} --name {handle.capitalize()}"))
    kernoid(f"account password {found}", "correct horse battery staple")
    return found


def register(tenant, name, machine, host, variables, more="", folder="/run/app"):
    """Registers the program at `<host>.example.org`; its id and secret are left there, for root alone."""
    project = id_in(kernoid(f"project add {tenant} --name {name}"))
    url = f"https://{host}.example.org"
    app = id_in(kernoid(
        f"app add {project} --name {name} --secret-stdin --redirect-uri {url}/auth/callback{more}", SECRET
    ))
    kernoid(f"app set-options {app} --backchannel-logout-uri {url}/auth/backchannel-logout")
    machine.succeed(f"install -d -m 0700 {folder}")
    machine.succeed(f"echo {SECRET} > {folder}/secret")
    machine.succeed(f"printf '%s\\n' {variables.format(id=app, secret=SECRET)} > {folder}/env")
