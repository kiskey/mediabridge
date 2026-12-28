# PROTOCOL.md — human summary of SRD §6/§11/§12 with test vectors

## Keys (SRD §6.5)
- catalog_key  = HKDF-SHA256(ikm=catalog_secret, salt=catalog_salt, info="mv.catalog.v1", 32)
- key_wrap_key = HKDF-SHA256(ikm=catalog_secret, salt=catalog_salt, info="mv.keywrap.v1",  32)
- record_key   = HKDF-SHA256(ikm=release DEK,    salt=nonce_prefix,  info="mv.record.v1",  32)

## Records (SRD §6.3)
nonce_i = nonce_prefix ‖ u64_be(i) (24 bytes)
aad_i   = "MVREC1" ‖ release_id[12] ‖ u64_be(i) ‖ u32_be(len(P_i))
wire_i  = XChaCha20-Poly1305 seal → ciphertext ‖ 16-byte tag (no header)

## DEK envelope (§6.4): aad = "MVKEY1" ‖ release_id[12]; {wrap_nonce b64(24), wrapped_dek b64(48)}

## Metadata envelope (§6.6): doc_type(u8) ‖ schema_version(u16 BE) ‖ payload_nonce(24) ‖ AEAD(catalog_key, aad="MVCAT1" ‖ doc_type ‖ ver ‖ u64_be(seq))

## Signatures (§6.6): canonical JSON = serde_json::to_vec of the declared struct (field order fixed by declaration; serde_json preserve_order enabled workspace-wide); envelope appends "signature": b64(Ed25519 over canonical bytes sans signature).

## Frozen vectors
tests/vectors/crypto.json holds: HKDF table, record 0 (1 MiB patterned plaintext bytes(range(256))*4096) wire SHA-256 + first/last 32 bytes, record 1 (3-byte plaintext) full wire hex, DEK wrap with kwk from secret 01×32/salt 02×16. Cross-check: scripts/gen_crypto_vectors.py (python-cryptography; both implementations agree byte-for-byte). Any change to §6 constants invalidates the fixture.
