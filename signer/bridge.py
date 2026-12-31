"""One request per isolated interpreter. No Exchange client or submission path."""

import json
import os
import re
import sys
import time
from decimal import Decimal
from pathlib import Path


MARKETS = {
    "mainnet": (10107, "api.hyperliquid.xyz"),
    "testnet": (11035, "api.hyperliquid-testnet.xyz"),
}
MAX_INPUT = 4096
MAX_BATCH_ORDERS = 8
MAX_TTL_MS = 30_000


def require(condition):
    if not condition:
        raise ValueError


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs))
    return obj


def reject_number(_):
    raise ValueError


def decode(data):
    return json.loads(data.decode("utf-8"), object_pairs_hook=unique_object,
                      parse_float=reject_number, parse_constant=reject_number)


def hex_id(value, digits):
    require(isinstance(value, str) and re.fullmatch(r"0x[0-9a-fA-F]{%d}" % digits, value))
    require(int(value, 16) != 0)
    return value.lower()


def amount(text, scale):
    # At most 13 digits per operand keeps products exact in Decimal's default context.
    require(isinstance(text, str) and re.fullmatch(r"(?:0|[1-9][0-9]{0,9})(?:\.[0-9]+)?", text))
    require(len(text.partition(".")[2]) <= scale)
    value = Decimal(text)
    require(value > 0)
    return value


def check_action(action, asset):
    require(isinstance(action, dict))
    if tuple(action) == ("type", "cancels"):
        require(action["type"] == "cancel" and isinstance(action["cancels"], list))
        require(1 <= len(action["cancels"]) <= MAX_BATCH_ORDERS)
        seen = set()
        for cancel in action["cancels"]:
            require(isinstance(cancel, dict) and tuple(cancel) == ("a", "o"))
            require(type(cancel["a"]) is int and cancel["a"] == asset
                    and type(cancel["o"]) is int and 0 < cancel["o"] < 2**64)
            require(cancel["o"] not in seen)
            seen.add(cancel["o"])
        return

    require(tuple(action) == ("type", "orders", "grouping"))
    require(action["type"] == "order" and action["grouping"] == "na")
    require(isinstance(action["orders"], list) and 1 <= len(action["orders"]) <= MAX_BATCH_ORDERS)
    ids, prices = set(), set()
    for order in action["orders"]:
        require(isinstance(order, dict) and tuple(order) == ("a", "b", "p", "s", "r", "t", "c"))
        require(type(order["a"]) is int and order["a"] == asset
                and type(order["b"]) is bool and order["r"] is False)
        require(order["t"] == {"limit": {"tif": "Alo"}})
        cloid = hex_id(order["c"], 32)
        price, size = amount(order["p"], 3), amount(order["s"], 2)
        require(cloid not in ids and price not in prices)
        ids.add(cloid)
        prices.add(price)
        for text in (order["p"], order["s"]):
            require("." not in text or not text.endswith("0"))
        require("." not in order["p"] or len(price.as_tuple().digits) <= 5)
        require(price * size >= Decimal("10.50"))


def check_time(request, now):
    nonce, end = request["nonce"], request["expiresAfter"]
    require(type(nonce) is int and type(end) is int)
    require(0 < nonce <= now + 1_000 and max(now, nonce) < end <= min(now, nonce) + MAX_TTL_MS)
    deadline = request["grantDeadline"]
    require(type(deadline) is int and end < deadline < 2**63)


def check_coverage(request, valid_until):
    require(type(valid_until) is int and request["expiresAfter"] < valid_until)
    # A resting order may need cleanup long after its submission window closes.
    if request["action"]["type"] == "order":
        require(request["grantDeadline"] <= valid_until)


def parse_request(line, now):
    require(len(line) <= MAX_INPUT and line.endswith(b"\n"))
    require(b"\n" not in line[:-1] and b"\r" not in line[:-2])
    request = decode(line)
    require(isinstance(request, dict) and request.keys() == {
        "network", "account", "signer", "nonce", "expiresAfter", "grantDeadline", "action"})
    require(request["network"] in MARKETS)
    request["account"] = hex_id(request["account"], 40)
    request["signer"] = hex_id(request["signer"], 40)
    require(request["signer"] != request["account"])
    check_time(request, now)
    check_action(request["action"], MARKETS[request["network"]][0])
    return request


def check_grant(request, grant, now):
    require(isinstance(grant, dict) and grant.keys() == {
        "enabled", "network", "account", "signer", "validUntil", "actions",
        "minPrice", "maxPrice", "maxOrderHype", "maxOrderUsdc"})
    require(grant["enabled"] is True and grant["network"] == request["network"])
    for field in ("account", "signer"):
        require(hex_id(grant[field], 40) == request[field])
    check_time(request, now)
    check_coverage(request, grant["validUntil"])
    require(grant["validUntil"] < 2**63)
    allowed = grant["actions"]
    require(isinstance(allowed, list) and len(allowed) == len(set(allowed)))
    require(set(allowed) <= {"buy", "sell", "cancel"})
    low, high = amount(grant["minPrice"], 3), amount(grant["maxPrice"], 3)
    max_size, max_value = amount(grant["maxOrderHype"], 2), amount(grant["maxOrderUsdc"], 5)
    require(low <= high)
    action = request["action"]
    require("cancel" in allowed)
    if action["type"] == "order":
        for order in action["orders"]:
            require(("buy" if order["b"] else "sell") in allowed)
            price, size = Decimal(order["p"]), Decimal(order["s"])
            require(low <= price <= high and size <= max_size and price * size <= max_value)


def check_roles(request, account_role, agent_role, agents):
    require(account_role["role"] == "user" and agent_role["role"] == "agent")
    require(hex_id(agent_role["data"]["user"], 40) == request["account"])
    require(isinstance(agents, list))
    match, = [a for a in agents if hex_id(a["address"], 40) == request["signer"]]
    check_coverage(request, match["validUntil"])


def verify_agent(request):
    import ssl
    from concurrent.futures import FIRST_EXCEPTION, ThreadPoolExecutor, wait
    from contextlib import closing
    from http.client import HTTPSConnection

    host = MARKETS[request["network"]][1]
    context = ssl.create_default_context()
    require(context.check_hostname and context.verify_mode == ssl.CERT_REQUIRED)

    def info(kind, user):
        # Independent connections, fixed origin, no redirects or action data.
        body = json.dumps({"type": kind, "user": user})
        with closing(HTTPSConnection(host, timeout=3.5, context=context)) as conn:
            conn.request("POST", "/info", body, {"Content-Type": "application/json"})
            with conn.getresponse() as reply:
                require(reply.status == 200)
                data = reply.read(16_385)
                require(len(data) <= 16_384)
                return decode(data)

    pool = ThreadPoolExecutor(max_workers=3)
    try:
        jobs = [pool.submit(info, "userRole", request["account"]),
                pool.submit(info, "userRole", request["signer"]),
                pool.submit(info, "extraAgents", request["account"])]
        _, pending = wait(jobs, timeout=4, return_when=FIRST_EXCEPTION)
        require(not pending)
        check_roles(request, *(job.result() for job in jobs))
    finally:
        # A stalled resolver must not delay the one-shot process's failure exit.
        pool.shutdown(wait=False, cancel_futures=True)


def wallet_backend():
    if sys.platform == "win32":
        from keyring.backends.Windows import WinVaultKeyring as Store
    elif sys.platform == "darwin":
        from keyring.backends.macOS import Keyring as Store
    elif sys.platform == "linux":
        from keyring.backends.SecretService import Keyring as Store
    else:
        raise ValueError

    return Store


def agent_wallet(request):
    from eth_account import Account

    Store = wallet_backend()
    service = f'hype-grid/{request["network"]}/{request["account"]}'
    secret = Store().get_password(service, request["signer"])
    require(isinstance(secret, str) and re.fullmatch(r"0x[0-9a-fA-F]{64}", secret))
    wallet = Account.from_key(secret)
    require(wallet.address.lower() == request["signer"])
    return wallet


def signature_json(signature):
    reply = {}
    for field in ("r", "s"):
        text = signature[field]
        require(isinstance(text, str) and re.fullmatch(r"0x[0-9a-fA-F]{1,64}", text))
        require(int(text, 16) > 0)
        reply[field] = f"0x{int(text, 16):064x}"
    require(type(signature["v"]) is int and signature["v"] in (27, 28))
    reply["v"] = signature["v"]
    return (json.dumps(reply, separators=(",", ":")) + "\n").encode("ascii")


def wall_ms():
    return time.time_ns() // 1_000_000


def local_grant():
    with Path(__file__).resolve().with_name("grant.json").open("rb") as stream:
        data = stream.read(MAX_INPUT + 1)
    require(len(data) <= MAX_INPUT)
    return decode(data)


def signing_library():
    from importlib.metadata import version

    require(version("hyperliquid-python-sdk") == "0.24.1" and version("keyring") == "25.7.0"
            and version("eth-account") == "0.13.7")
    from hyperliquid.utils.signing import sign_l1_action
    return sign_l1_action


def preload():
    # Import classes only. Never open the keyring, read the local grant,
    # contact the network or construct a wallet while awaiting input.
    signing_library()
    wallet_backend()
    import ssl
    import http.client
    import concurrent.futures


def run():
    require(sys.flags.isolated and len(sys.argv) == 1)
    if os.environ.pop("HYPE_GRID_PRELOAD", None) == "1":
        preload()
    line = sys.stdin.buffer.read(MAX_INPUT + 1)
    request = parse_request(line, wall_ms())
    check_grant(request, local_grant(), wall_ms())
    sign_l1_action = signing_library()
    verify_agent(request)
    check_time(request, wall_ms())
    wallet = agent_wallet(request)
    check_grant(request, local_grant(), wall_ms())
    result = sign_l1_action(wallet, request["action"], None, request["nonce"],
                            request["expiresAfter"], request["network"] == "mainnet")
    check_grant(request, local_grant(), wall_ms())
    return signature_json(result)


if __name__ == "__main__":
    try:
        # Silence library diagnostics at fd level, reserving one non-inheritable reply fd.
        output = os.dup(1)
        with open(os.devnull, "wb") as sink:
            os.dup2(sink.fileno(), 1)
            os.dup2(sink.fileno(), 2)
        response = run()
        require(os.write(output, response) == len(response))
    except BaseException:
        os._exit(1)
    os._exit(0)
