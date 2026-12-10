# SSH test keys

Throwaway Ed25519 keys made with `ssh-keygen` for `tests/sftp_server.rs` only. They protect
nothing; never use them anywhere else.

| File | Use | SHA256 fingerprint (`ssh-keygen -lf`) |
| --- | --- | --- |
| `host_ed25519` | host key of the in-process SFTP server | `SHA256:v8CXgiIBHmA+JTRdwNQKALS+3b5DF/fFfOyfetiNmcg` |
| `client_ed25519` (+ `.pub`) | client key the server accepts | `SHA256:z/a3ySyUHObETu6sBhS2YXFl0K9k9gDj3dI7M/N+iAM` |
| `client_encrypted_ed25519` | client key encrypted with the passphrase `correct horse` | `SHA256:u/MUBt7nUGsh4TwYZFwgHJ9XG6iwuvcSAXyNtP5C/H4` |
