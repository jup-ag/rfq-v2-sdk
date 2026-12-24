"""Tests for the ``sign_transaction`` test helper."""

import base64

from solders.hash import Hash
from solders.instruction import AccountMeta, Instruction
from solders.keypair import Keypair
from solders.message import MessageV0, to_bytes_versioned
from solders.pubkey import Pubkey
from solders.signature import Signature
from solders.transaction import VersionedTransaction

from tests.common import sign_transaction


def test_signs_own_slot_when_another_signer_is_first():
    taker, maker = Keypair(), Keypair()
    ix = Instruction(
        Pubkey.default(),
        b"\x01",
        [AccountMeta(taker.pubkey(), True, True), AccountMeta(maker.pubkey(), True, False)],
    )
    message = MessageV0.try_compile(taker.pubkey(), [ix], [], Hash.default())
    unsigned = VersionedTransaction.populate(message, [Signature.default()] * 2)

    signed_b64 = sign_transaction(base64.b64encode(bytes(unsigned)).decode(), maker)

    signed = VersionedTransaction.from_bytes(base64.b64decode(signed_b64))
    assert signed.signatures[1].verify(maker.pubkey(), to_bytes_versioned(signed.message))
    assert signed.signatures[0] == Signature.default()
