"""Runs the streaming example and senders.rt against a mock server. See "Tests" in ../README.md.

The server reads with the proto2 stubs of the Python SDK, which refuse a message that lacks a required field.
"""

import os
import queue
import socket
import subprocess
import threading
import time
from concurrent import futures
from pathlib import Path

import grpc
import pytest
from rfq_sdk.protos import market_maker_pb2 as pb
from rfq_sdk.protos import market_maker_pb2_grpc as rpc

ROOT = Path(__file__).resolve().parent.parent
EXAMPLE = Path(os.environ.get("STREAMING", ROOT / "bazel-bin/examples/streaming/streaming"))
SENDERS = Path(os.environ.get("SENDERS", ROOT / "bazel-bin/tests/senders"))
TOKEN = "test-token-that-must-not-be-printed"
# HTTP/2 lets each side send 64 KiB, and then only what the other side makes room for. With this name, one quote is
# more than that, and so is the server's first answer, which repeats it.
MAKER = "maker" * 20_000
BID, ASK, VOLUME = 150_000_000, 151_000_000, 2_000_000_000
LAST = 41


class Server(rpc.MarketMakerIngestionServiceServicer):
    """Plays one session: answers three quotes, offers a swap, pings, and ends the quote stream when it is `done`."""

    def __init__(self, last=LAST, knows_maker=True, answers_swaps=True, refuses=None, reads_after=0):
        self.last = last
        self.knows_maker = knows_maker
        self.answers_swaps = answers_swaps
        self.refuses = refuses
        self.reads_after = reads_after
        self.quotes = []
        self.swap_messages = queue.Queue()
        self.requests = []
        self.done = threading.Event()

    def check(self, request, context):
        self.requests.append(request)
        if request == self.refuses or dict(context.invocation_metadata()).get("x-api-key") != TOKEN:
            context.abort(grpc.StatusCode.UNAUTHENTICATED, "bad key\nand a line of its own")

    def GetLastSequenceNumber(self, request, context):
        self.check(request, context)
        message = request.maker_id if self.knows_maker else "who is that?"
        return pb.SequenceNumberResponse(success=self.knows_maker, last_sequence_number=self.last, message=message)

    def GetAllOrderbooks(self, request, context):
        self.check(request, context)
        return pb.GetAllOrderbooksResponse(orderbooks=[], timestamp=1)

    def GetQuotes(self, request, context):
        self.check(request, context)
        return pb.GetQuotesResponse(quotes=[])

    def StreamQuotes(self, quotes, context):
        self.check("StreamQuotes", context)
        time.sleep(self.reads_after)
        for quote in quotes:
            self.quotes.append(quote)
            yield pb.QuoteUpdate(update_type=pb.UPDATE_TYPE_NEW)
            if len(self.quotes) == 3:
                self.done.wait(60)
                return

    def StreamSwap(self, messages, context):
        self.check("StreamSwap", context)
        if self.answers_swaps:
            yield pb.SwapUpdate(message_type=pb.SWAP_MESSAGE_TYPE_CONNECTION_READY, status_message="ready")
            yield pb.SwapUpdate(
                message_type=pb.SWAP_MESSAGE_TYPE_SWAP_AVAILABLE, swap_uuid="swap-1", unsigned_transaction="AAAA"
            )
            yield pb.SwapUpdate(message_type=pb.SWAP_MESSAGE_TYPE_PING)
        for message in messages:
            self.swap_messages.put(message)
            if self.answers_swaps and message.message_type == pb.SWAP_MESSAGE_TYPE_PING:
                yield pb.SwapUpdate(message_type=pb.SWAP_MESSAGE_TYPE_PONG)


@pytest.fixture
def serve():
    """Starts servers, and stops them after the test."""
    servers = []

    def start(service, credentials=None):
        # By default it makes more room by itself, and then nobody has to wait for it to read.
        server = grpc.server(futures.ThreadPoolExecutor(8), options=[("grpc.http2.bdp_probe", 0)])
        rpc.add_MarketMakerIngestionServiceServicer_to_server(service, server)
        address = "127.0.0.1:0"
        port = server.add_secure_port(address, credentials) if credentials else server.add_insecure_port(address)
        server.start()
        servers.append((service, server))
        return port

    yield start
    for service, server in servers:
        service.done.set()
        server.stop(None).wait()


def start_example(endpoint, token=TOKEN, arguments=(BID, ASK, VOLUME), **environment):
    environment = {
        "RFQ_ENDPOINT": endpoint,
        "MM_MAKER_ID": MAKER,
        "MM_MAKER_ADDRESS": "address",
        "MM_AUTH_TOKEN": token,
        **environment,
    }
    return subprocess.Popen(
        [EXAMPLE, *map(str, arguments)],
        env={name: value for name, value in environment.items() if value is not None},
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )


def finish(example, seconds=20):
    try:
        output, _ = example.communicate(timeout=seconds)
    except subprocess.TimeoutExpired:
        example.kill()
        pytest.fail(f"the example still runs: {example.communicate()[0]}")
    assert TOKEN not in output
    assert example.returncode == 1, output
    return output


def wait_for(condition, seconds=20):
    end = time.monotonic() + seconds
    while not condition():
        assert time.monotonic() < end, "it took too long"
        time.sleep(0.01)


def check_session(server, example):
    """Follows one session to its end."""
    wait_for(lambda: len(server.quotes) == 3)
    pong = server.swap_messages.get(timeout=20)
    server.done.set()
    output = finish(example)

    first, books, quotes = server.requests[:3]
    assert (first.maker_id, first.auth_token) == (MAKER, TOKEN)
    assert books.cluster == pb.CLUSTER_MAINNET
    assert quotes.auth_token == TOKEN and quotes.token_pair == server.quotes[0].token_pair

    assert [quote.sequence_number for quote in server.quotes] == [LAST + 1, LAST + 2, LAST + 3]
    now = time.time() * 1e6
    for quote in server.quotes:
        assert [(it.volume, it.price) for it in quote.bid_levels] == [(VOLUME, BID)]
        assert [(it.volume, it.price) for it in quote.ask_levels] == [(VOLUME, ASK)]
        assert (quote.maker_id, quote.maker_address) == (MAKER, "address")
        assert (quote.cluster, quote.lot_size_base, quote.quote_expiry_time) == (pb.CLUSTER_MAINNET, 1000, 30)
        assert now - 60e6 < quote.timestamp <= now
        base, other = quote.token_pair.base_token, quote.token_pair.quote_token
        assert (base.symbol, base.decimals, base.address) == ("SOL", 9, "So11111111111111111111111111111111111111112")
        assert (other.symbol, other.decimals) == ("USDC", 6)
        assert other.address == "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"

    # The swap wasn't signed, so the answer to the ping is all that was sent.
    assert pong.message_type == pb.SWAP_MESSAGE_TYPE_PONG
    assert server.swap_messages.empty()
    assert "swap-1" in output and "UPDATE_TYPE_NEW" in output
    assert "the server ended the quote stream" in output


def test_session(serve):
    server = Server()
    check_session(server, start_example(f"http://127.0.0.1:{serve(server)}/"))


@pytest.fixture(scope="module")
def certificates(tmp_path_factory):
    """An authority of our own, and a certificate from it for `localhost`."""
    folder = tmp_path_factory.mktemp("certificates")

    def openssl(*words):
        subprocess.run(["openssl", *words], cwd=folder, check=True, capture_output=True)

    key = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"]
    openssl("req", "-x509", *key, "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=test authority", "-days", "2")
    openssl("req", *key, "-keyout", "key.pem", "-out", "request.pem", "-subj", "/CN=localhost")
    (folder / "names").write_text("subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:false\n")
    signed = ["-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-days", "2", "-extfile", "names"]
    openssl("x509", "-req", "-in", "request.pem", "-out", "chain.pem", *signed)
    return folder


@pytest.fixture
def secure(certificates):
    return grpc.ssl_server_credentials([((certificates / "key.pem").read_bytes(), (certificates / "chain.pem").read_bytes())])


def test_session_over_tls(serve, certificates, secure):
    server = Server()
    endpoint = f"https://localhost:{serve(server, secure)}"
    check_session(server, start_example(endpoint, SSL_CERT_FILE=str(certificates / "ca.pem")))


@pytest.mark.parametrize(
    "host, trusts, reason", [("localhost", False, "UnknownIssuer"), ("127.0.0.1", True, "not valid for name")]
)
def test_refuses_a_certificate_that_is_not_the_servers(serve, certificates, secure, host, trusts, reason):
    server = Server()
    roots = {"SSL_CERT_FILE": str(certificates / "ca.pem")} if trusts else {}
    output = finish(start_example(f"https://{host}:{serve(server, secure)}", **roots))
    assert "can't connect" in output and reason in output
    assert server.requests == []


def test_never_falls_back_to_plain_text(serve):
    server = Server()
    output = finish(start_example(f"https://127.0.0.1:{serve(server)}"))
    assert "can't connect" in output
    assert server.requests == []


def test_shows_why_the_server_refuses_a_call(serve):
    output = finish(start_example(f"http://127.0.0.1:{serve(Server())}", token="another-token"))
    assert "Unauthenticated" in output and "bad key" in output
    assert "\nand a line of its own" not in output and "another-token" not in output


def test_stops_if_the_server_has_no_sequence_number(serve):
    server = Server(knows_maker=False)
    output = finish(start_example(f"http://127.0.0.1:{serve(server)}"))
    assert "who is that?" in output
    assert server.quotes == []


@pytest.mark.parametrize("stream, name", [("StreamQuotes", "quote stream"), ("StreamSwap", "swap stream")])
def test_shows_why_the_server_refuses_a_stream(serve, stream, name):
    output = finish(start_example(f"http://127.0.0.1:{serve(Server(refuses=stream))}"))
    assert f"the {name} broke off" in output and "bad key" in output


def test_stops_after_the_last_sequence_number(serve):
    server = Server(last=2**64 - 2)
    output = finish(start_example(f"http://127.0.0.1:{serve(server)}"))
    assert "no sequence number left" in output
    assert [quote.sequence_number for quote in server.quotes] == [2**64 - 1]


def cpu_seconds(process: subprocess.Popen) -> float:
    """The CPU time that a process has used so far."""
    user, system = Path(f"/proc/{process.pid}/stat").read_text().rsplit(")", 1)[1].split()[11:13]
    return (int(user) + int(system)) / os.sysconf("SC_CLK_TCK")


def test_rests_while_it_waits(serve):
    server = Server()
    example = start_example(f"http://127.0.0.1:{serve(server)}")
    wait_for(lambda: len(server.quotes) == 3)
    before = cpu_seconds(example)
    time.sleep(2)
    used = cpu_seconds(example) - before
    server.done.set()
    finish(example)
    assert used < 0.5, "it keeps a CPU core busy"


def test_two_tasks_can_send_on_one_stream(serve):
    """The server has no room for their quotes at first, so both wait. Neither may be left behind."""
    server = Server(reads_after=1)
    environment = {"RFQ_ENDPOINT": f"http://127.0.0.1:{serve(server)}", "MM_AUTH_TOKEN": TOKEN, "MM_MAKER_ID": MAKER}
    subprocess.run([SENDERS], env=environment, timeout=20, check=True)
    assert {quote.sequence_number for quote in server.quotes} == {1, 2}


def test_gives_up_when_the_server_falls_silent(serve):
    """The first server answers no ping. The second answers them all, but no quote after the third."""
    servers = [Server(answers_swaps=False), Server()]
    examples = [start_example(f"http://127.0.0.1:{serve(server)}") for server in servers]
    outputs = [finish(example, seconds=45) for example in examples]
    assert "no answer to our pings" in outputs[0] and "no answer to our quotes" in outputs[1]
    kinds = [[message.message_type for message in server.swap_messages.queue] for server in servers]
    assert [it.count(pb.SWAP_MESSAGE_TYPE_PING) for it in kinds] == [2, 3]


def test_gives_up_on_a_server_that_only_lets_it_connect():
    with socket.create_server(("127.0.0.1", 0)) as server:
        port = server.getsockname()[1]
        examples = [start_example(f"{scheme}://127.0.0.1:{port}") for scheme in ("https", "http")]
        outputs = [finish(example) for example in examples]
    assert "no connection in time" in outputs[0] and "DeadlineExceeded" in outputs[1]


@pytest.mark.parametrize(
    "change, complaint",
    [
        ({"token": None}, "MM_AUTH_TOKEN"),
        ({"token": ""}, "MM_AUTH_TOKEN"),
        ({"token": "two\nlines"}, "auth token"),
        ({"endpoint": "127.0.0.1:1"}, "https://HOST"),
        ({"endpoint": "grpc://127.0.0.1:1"}, "https://HOST"),
        ({"endpoint": "http://user@127.0.0.1:1"}, "https://HOST"),
        ({"endpoint": "http://127.0.0.1:1"}, "can't connect"),
        ({"arguments": (0, ASK, VOLUME)}, "ZeroLevel"),
        ({"arguments": (BID, ASK)}, "BID ASK VOLUME"),
        ({"arguments": (BID, ASK, VOLUME, VOLUME)}, "BID ASK VOLUME"),
        ({"arguments": (BID, "-1", VOLUME)}, "BID ASK VOLUME"),
        ({"arguments": (ASK, BID, VOLUME)}, "BID has to be below ASK"),
    ],
)
def test_refuses_bad_settings(serve, change, complaint):
    server = Server()
    settings = {"endpoint": f"http://127.0.0.1:{serve(server)}", **change}
    output = finish(start_example(**settings))
    assert complaint in output
    assert server.quotes == []
