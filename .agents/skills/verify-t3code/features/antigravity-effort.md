# Antigravity の推論強度

1. Antigravity を有効にした検証環境で、コンポーザーのモデル選択を開く。
2. **Antigravity** から **Gemini 4 Hydrogen**、**Gemini 4 Carbon**、**Gemini 4 Neon** を選ぶ。Hydrogen と Neon の **Effort** 欄には `low`、`medium`、`high`、`xhigh` が並ぶ。Carbon の候補は `low`、`medium`、`high`。保存済みの値が候補にない場合、Hydrogen と Carbon は `medium`、Neon は `high` が選ばれる。
3. **Orchestrator (Neon)** に切り替える。**Effort** 欄が消えることを確認する。
4. 保存済みモデルが `gemini-4-neon-high` のスレッドで `xhigh` を選び、送信する。実行が完了し、実行履歴に `xhigh` が保存されることを確認する。

実際の推論を使わずに API と CLI 引数を確認するには、次の統合テストを実行する。テスト用の CLI は `--model gemini-4-neon --effort xhigh` を受け取る。

```sh
cargo test --locked -p t3-server --test http antigravity_fake_cli_answers_normal_and_swarm_worker_runs
```
