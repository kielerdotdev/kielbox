# Synthetic ShareX fixtures

These files are **synthetic**: written by hand for the `sharex` import tests from the
documented shape of ShareX's settings files, not copied from a real installation or
from ShareX's source. Names, keys, tokens and URLs are made up.

`basic/` exercises what Newtonsoft.Json accepts and `serde_json` does not: a UTF-8 BOM
(`ApplicationConfig.json`), trailing commas, and `History.json`'s comma-separated entries
without enclosing brackets. The S3 secret is a fake `$DPAPIEncrypted$` value that the tests
"decrypt" by reversing the bytes.
