# Entire checkpoint from a Claude Code file write

The three data files are a minimised recording for the read-only Entire
checkpoint reader. Entire CLI `16cbf0d` recorded a real Claude Code session
with telemetry disabled in a disposable Git repository. The user commit
`83eae06` carried the trailer
`Entire-Checkpoint: 01M8SF5PXTED0TY8ZM4MGRR258`. Entire pushed its tree
at `18c457e` to
`refs/entire/checkpoints/58/01M8SF5PXTED0TY8ZM4MGRR258`.

Load `metadata.json` from that ref's tree. Its session entry points to
`0/metadata.json` and `0/transcript.jsonl`. The recorded tool call
`toolu_017r3gRDF6ajAZ9f2LYea4Lg` successfully wrote `hello.py`.
The write's content is the content of the recorded file.

Only the identity, format, file attribution and successful write fields
are retained. The recorded file path has been made repository-relative.
The full model transcript, local paths, unrelated tool calls, metrics
and prompts were left in the private source recording.
