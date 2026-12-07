# Antigravity の使用上限

サイドバーの **使用量** から **上限** を開く。**Antigravity** の欄には、CLI が返したモデル群の残量とリセット時刻を表示する。取得元は **Antigravity CLI** と表示される。**上限を再取得** で再照会する。

## 確認手順

1. サインイン済みの `agy` を使える環境で、Antigravity を有効にした検証用 `t3d` をループバックの空きポートと一時データディレクトリで起動する。
2. **使用量** から **上限** を開く。`GET /api/usage/limits` の `antigravity` に含まれる残量が、整数に丸めて画面に表示されることを確認する。0% を超えて 1% 未満なら **<1%** と表示される。
3. カードの詳細を開く。`resets_at` がある枠でリセット時刻が表示されることを確認する。
4. **上限を再取得** を押し、`GET /api/usage/limits?refresh=1` と画面表示を確認する。
5. 検証用設定の `providers.antigravity_bin` を存在しないパスに変えて再起動する。画面に CLI が見つからない理由が表示されることを確認する。

週の上限に達して CLI が無効と報告した5時間枠は、表示対象から外れる。値の読み取りは `crates/server/src/limits/antigravity.rs`、画面は `web/js/usage-monitor.js` を確認する。
