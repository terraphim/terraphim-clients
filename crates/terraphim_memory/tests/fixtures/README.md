# Learning fixtures

`learning-written-by-serde_yaml-0.9.34.md` is a shared-learning file written
by `MarkdownLearningStore::save` when terraphim_memory still used serde_yaml
0.9.34 (`serde_yaml v0.9.34+deprecated`).

It was recorded on linux-laptop-gpu on 2026-12-12, from a fresh clone of
terraphim-clients at d2ecc322bc323312f11aea66a15761e405377ae3 (branch
`task/3720-clients-3.0`). The learning was the one built by
`tests/support/sample_learning.rs`, saved by a one-off test that called
`store.save(&sample_learning::learning())` into an empty directory. That test
is not kept, because the code it ran no longer exists.

`tests/learning_yaml_files.rs` checks that this file reads back unchanged
through the terraphim_yaml build. terraphim_agent's injector test reads the
same file. The file is test input only; do not regenerate it with the current
code.
