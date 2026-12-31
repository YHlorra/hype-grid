"""Offline parser tests. No SDK, credentials, account requests or signing."""

import json
import runpy
import subprocess
import sys
import unittest
from pathlib import Path
from threading import Barrier
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().with_name("bridge.py")
bridge = runpy.run_path(str(SCRIPT))
NOW = 1_700_000_000_000
OWNER = "0x" + "a" * 40
AGENT = "0x" + "b" * 40


def wire(data):
    return json.dumps(data, separators=(",", ":")).encode() + b"\n"


class ParserTests(unittest.TestCase):
    def setUp(self):
        self.order = dict(a=10107, b=True, p="35", s="0.3", r=False,
                          t={"limit": {"tif": "Alo"}}, c="0x" + "c" * 32)
        self.request = dict(network="mainnet", account=OWNER, signer=AGENT,
                            nonce=NOW, expiresAfter=NOW + 10_000, grantDeadline=NOW + 15_000,
                            action=dict(type="order", orders=[self.order], grouping="na"))
        self.grant = dict(enabled=True, network="mainnet", account=OWNER, signer=AGENT,
                          actions=["buy", "sell", "cancel"], validUntil=NOW + 15_000,
                          minPrice="35", maxPrice="37", maxOrderHype="0.3", maxOrderUsdc="10.50")

    def check(self):
        parsed = bridge["parse_request"](wire(self.request), NOW)
        bridge["check_grant"](parsed, self.grant, NOW)
        self.assertEqual(wire(parsed), wire(self.request))

    def test_order_and_cancel(self):
        self.check()
        self.order["b"] = False
        self.check()
        self.request["network"] = self.grant["network"] = "testnet"
        self.order["a"] = 11035
        self.check()
        self.request["action"] = dict(type="cancel", cancels=[dict(a=11035, o=2**64 - 1)])
        self.check()
        self.grant["actions"] = ["buy"]
        with self.assertRaises(ValueError):
            self.check()

    def test_new_orders_need_direction_and_cancel(self):
        for buy, direction in [(True, "buy"), (False, "sell")]:
            self.order["b"] = buy
            for actions in ([direction], ["buy", "sell"], ["cancel"]):
                self.grant["actions"] = actions
                with self.subTest(buy=buy, actions=actions), self.assertRaises(ValueError):
                    self.check()
            self.grant["actions"] = [direction, "cancel"]
            self.check()
        self.grant["actions"] = ["cancel"]
        self.request["action"] = dict(type="cancel", cancels=[dict(a=10107, o=1)])
        self.check()

    def test_identity_and_time(self):
        for patch in [dict(network="other"), dict(signer=OWNER), dict(signer="0x" + "0" * 40),
                      dict(account="x"), dict(account="0x" + "d" * 40), dict(vaultAddress=None),
                      dict(nonce=True), dict(nonce=NOW + 1001), dict(nonce=NOW - 30_001),
                      dict(expiresAfter=NOW), dict(expiresAfter=NOW + 30_001),
                      dict(expiresAfter=NOW + 1, nonce=NOW + 1)]:
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                parsed = bridge["parse_request"](wire(self.request | patch), NOW)
                bridge["check_grant"](parsed, self.grant, NOW)

    def test_grant_deadline_required_and_after_request(self):
        missing = self.request.copy()
        del missing["grantDeadline"]
        with self.assertRaises(ValueError):
            bridge["parse_request"](wire(missing), NOW)
        for deadline in (True, None, "1700000015000", 2**63, NOW, self.request["expiresAfter"]):
            with self.subTest(deadline=deadline), self.assertRaises(ValueError):
                bridge["parse_request"](wire(self.request | dict(grantDeadline=deadline)), NOW)

    def test_local_coverage_for_order_and_cleanup(self):
        self.request["expiresAfter"] = NOW + 5_000
        self.check()  # Exactly covers the binding.
        self.grant["validUntil"] = self.request["grantDeadline"] - 1
        with self.assertRaises(ValueError):
            self.check()
        self.request["action"] = dict(type="cancel", cancels=[dict(a=10107, o=1)])
        self.check()
        self.grant["validUntil"] = self.request["expiresAfter"]
        with self.assertRaises(ValueError):
            self.check()

    def test_agent_coverage_for_order_and_cleanup(self):
        self.request["expiresAfter"] = NOW + 5_000
        user = {"role": "user"}
        agent = {"role": "agent", "data": {"user": OWNER}}
        row = {"address": AGENT, "validUntil": self.request["grantDeadline"]}
        check = bridge["check_roles"]
        check(self.request, user, agent, [row])
        row["validUntil"] -= 1
        with self.assertRaises(ValueError):
            check(self.request, user, agent, [row])
        self.request["action"] = dict(type="cancel", cancels=[dict(a=10107, o=1)])
        check(self.request, user, agent, [row])
        row["validUntil"] = self.request["expiresAfter"]
        with self.assertRaises(ValueError):
            check(self.request, user, agent, [row])

    def test_deny_without_exact_local_grant(self):
        for patch in [dict(enabled=False), dict(enabled=1), dict(network="testnet"),
                      dict(signer=OWNER), dict(account=AGENT), dict(actions=["sell"]),
                      dict(actions=["buy", "transfer"]), dict(validUntil=NOW + 10_000),
                      dict(minPrice="35.001"), dict(maxPrice="34"), dict(maxOrderHype="0.29"),
                      dict(maxOrderUsdc="10.49999"), dict(maxOrderUsdc="NaN"), dict(extra=1)]:
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                bridge["check_grant"](self.request, self.grant | patch, NOW)
        with self.assertRaises(ValueError):
            bridge["check_grant"](self.request, self.grant, NOW + 10_000)

    def test_deny_wrong_owner_or_expired_agent(self):
        user = {"role": "user"}
        agent = {"role": "agent", "data": {"user": OWNER}}
        row = {"address": AGENT, "validUntil": NOW + 20_000}
        check = bridge["check_roles"]
        check(self.request, user, agent, [row])
        for owner, signer, rows in [({"role": "vault"}, agent, [row]),
                                    ({"role": "subAccount"}, agent, [row]), (user, user, [row]),
                                    (user, agent | {"data": {"user": AGENT}}, [row]),
                                    (user, agent, []), (user, agent, [row, row]),
                                    (user, agent, [row | {"address": OWNER}]),
                                    (user, agent, [row | {"validUntil": NOW + 10_000}])]:
            with self.assertRaises(ValueError):
                check(self.request, owner, signer, rows)

    def test_three_parallel_role_checks_with_offline_transport(self):
        import ssl
        from contextlib import nullcontext
        from types import SimpleNamespace

        context = SimpleNamespace(check_hostname=True, verify_mode=ssl.CERT_REQUIRED)
        replies = {("userRole", OWNER): {"role": "user"},
                   ("userRole", AGENT): {"role": "agent", "data": {"user": OWNER}},
                   ("extraAgents", OWNER): [{"address": AGENT, "validUntil": NOW + 20_000}]}
        self.batch()
        self.check()
        arrivals = Barrier(3, timeout=2)
        closed = []
        test = self

        class OfflineConnection:
            def __init__(self, host, *, timeout, context):
                test.assertEqual((host, timeout), ("api.hyperliquid.xyz", 3.5))
                test.assertTrue(context.check_hostname)
                test.assertEqual(context.verify_mode, ssl.CERT_REQUIRED)

            def request(self, method, path, body, headers):
                test.assertEqual((method, path), ("POST", "/info"))
                fields = json.loads(body)
                test.assertEqual(set(fields), {"type", "user"})
                self.key = fields["type"], fields["user"]
                arrivals.wait()  # A serial implementation cannot reach this rendezvous.

            def getresponse(self):
                return nullcontext(SimpleNamespace(status=200, read=lambda n: wire(replies[self.key])[:n]))

            def close(self):
                closed.append(self.key)

        with patch("http.client.HTTPSConnection", OfflineConnection), \
                patch("ssl.create_default_context", return_value=context):
            bridge["verify_agent"](self.request)
            self.assertCountEqual(closed, replies.keys())
            replies["userRole", AGENT] = {"role": "user"}
            with self.assertRaises(ValueError):
                bridge["verify_agent"](self.request)
            context.check_hostname = False
            with self.assertRaises(ValueError):
                bridge["verify_agent"](self.request)
            context.check_hostname, context.verify_mode = True, ssl.CERT_NONE
            with self.assertRaises(ValueError):
                bridge["verify_agent"](self.request)

    def batch(self):
        self.grant.update(minPrice="35", maxPrice="42", maxOrderHype="0.3", maxOrderUsdc="12.60")
        self.request["action"]["orders"] = [self.order | dict(
            b=bool(i % 2), p=str(35+i), c=f"0x{i+1:032x}") for i in range(8)]

    def test_eight_mixed_orders_and_all_later_rows_are_checked(self):
        self.batch()
        self.assertLessEqual(len(wire(self.request)), bridge["MAX_INPUT"])
        self.check()
        rows = self.request["action"]["orders"]
        for change in [dict(a=11035), dict(c=rows[0]["c"]), dict(p=rows[0]["p"]),
                       dict(p="43"), dict(s="0.31"), dict(b=1), dict(r=True),
                       dict(t={"limit":{"tif":"Gtc"}})]:
            old=rows[-1]
            rows[-1]=old | change
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.check()
            rows[-1]=old
        for count in [0,9]:
            self.request["action"]["orders"] = rows[:count] if count==0 else rows+[rows[0]]
            with self.assertRaises(ValueError):
                self.check()
        self.request["action"]["orders"]=rows
        for permission in ["buy","sell"]:
            self.grant["actions"]=[permission,"cancel"]
            with self.assertRaises(ValueError):
                self.check()

    def test_batch_cancels_validate_each_oid_and_bound_length(self):
        rows=[dict(a=10107,o=i+1) for i in range(8)]
        self.request["action"]=dict(type="cancel",cancels=rows)
        self.check()
        for invalid in [rows[:-1]+[dict(a=11035,o=9)], rows[:-1]+[rows[0]],
                        rows[:-1]+[dict(a=10107,o=True)],rows+[dict(a=10107,o=9)],[]]:
            self.request["action"]["cancels"]=invalid
            with self.assertRaises(ValueError):
                self.check()

    def test_deny_order_changes(self):
        for patch in [dict(a=11035), dict(b=1), dict(p="35.00"), dict(p=35), dict(p="35e0"),
                      dict(p="035"), dict(p="123.456"), dict(p="35.0001"), dict(p="-35"),
                      dict(s="0.29"), dict(s="0.301"), dict(s="0.30"), dict(r=0), dict(r=True),
                      dict(t={"limit": {"tif": "Gtc"}}), dict(t={"limit": {"tif": "Alo", "x": 1}}),
                      dict(c="0x" + "0" * 32), dict(extra=None)]:
            self.request["action"]["orders"] = [self.order | patch]
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                bridge["parse_request"](wire(self.request), NOW)

    def test_deny_other_actions_and_reordered_keys(self):
        action = self.request["action"]
        invalid = [dict(type="scheduleCancel"), dict(type="withdraw3"),
                   action | dict(builder={}), action | dict(grouping="normalTpsl"),
                   action | dict(orders=[self.order, self.order]), dict(reversed(action.items())),
                   action | dict(orders=[dict(reversed(self.order.items()))])]
        for cancel in [dict(a=10107, o=True), dict(a=10107, o=0), dict(a=10107, o=2**64),
                       dict(a=11035, o=2), dict(o=1, a=10107), dict(a=10107, o=3, f=True)]:
            invalid.append(dict(type="cancel", cancels=[cancel]))
        for bad in invalid:
            with self.assertRaises(ValueError):
                bridge["parse_request"](wire(self.request | dict(action=bad)), NOW)

    def test_strict_frame(self):
        line = wire(self.request)
        for bad in [line[:-1], line * 2, b" " * 4096 + line, b"\xff\n", line + b"\n",
                    line.replace(b'"b":true', b'"b":false,"b":true'),
                    line.replace(b'10107', b'10107.0'), line.replace(b'10107', b'NaN')]:
            with self.assertRaises(ValueError):
                bridge["parse_request"](bad, NOW)

    def test_preload_does_not_read_grants_credentials_or_roles(self):
        from unittest.mock import Mock, patch
        forbidden = Mock(side_effect=AssertionError("preload crossed the input boundary"))
        library, backend = Mock(), Mock()
        with patch.dict(bridge["preload"].__globals__, signing_library=library, wallet_backend=backend,
                        agent_wallet=forbidden, local_grant=forbidden, verify_agent=forbidden):
            bridge["preload"]()
        library.assert_called_once_with()
        backend.assert_called_once_with()
        backend.return_value.assert_not_called()
        library.return_value.assert_not_called()
        forbidden.assert_not_called()

    def test_revocation_after_preload_still_blocks_the_signature(self):
        from io import BytesIO
        from types import SimpleNamespace
        from unittest.mock import Mock, patch
        fake_sys = SimpleNamespace(flags=SimpleNamespace(isolated=1), argv=["bridge.py"],
                                   stdin=SimpleNamespace(buffer=BytesIO(wire(self.request))))
        roles, sign, wallet = Mock(), Mock(), Mock()
        grant = Mock(side_effect=[self.grant, self.grant | {"enabled": False}])
        with patch.dict(bridge["run"].__globals__, sys=fake_sys, wall_ms=lambda: NOW,
                        wallet_backend=Mock(), signing_library=lambda: sign, agent_wallet=wallet,
                        local_grant=grant, verify_agent=roles), patch.dict("os.environ", HYPE_GRID_PRELOAD="1"):
            with self.assertRaises(ValueError):
                bridge["run"]()
        roles.assert_called_once()
        wallet.assert_called_once()
        self.assertEqual(grant.call_count, 2)
        sign.assert_not_called()

    def test_preload_rejects_disabled_grant_before_network_or_wallet_access(self):
        from io import BytesIO
        from types import SimpleNamespace
        from unittest.mock import Mock, patch
        fake_sys = SimpleNamespace(flags=SimpleNamespace(isolated=1), argv=["bridge.py"],
                                   stdin=SimpleNamespace(buffer=BytesIO(wire(self.request))))
        forbidden = Mock(side_effect=AssertionError("revoked grant reached sensitive stage"))
        with patch.dict(bridge["run"].__globals__, sys=fake_sys, wall_ms=lambda: NOW,
                        wallet_backend=Mock(), signing_library=lambda: forbidden, agent_wallet=forbidden,
                        local_grant=lambda: self.grant | {"enabled": False}, verify_agent=forbidden), \
                patch.dict("os.environ", HYPE_GRID_PRELOAD="1"):
            with self.assertRaises(ValueError):
                bridge["run"]()
        forbidden.assert_not_called()

    def test_silent_process_rejection_before_grant(self):
        for line in [b'{"unexpected":"do-not-echo"}\n', b'{}\n{}\n', b'x' * 4097]:
            result = subprocess.run([sys.executable, "-I", "-B", "-S", str(SCRIPT)],
                                    input=line, capture_output=True, timeout=5)
            self.assertEqual((result.returncode, result.stdout, result.stderr), (1, b"", b""))


if __name__ == "__main__":
    unittest.main()
