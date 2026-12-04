# 会話の Typst プレビュー

Typst CLI と `sandbox-exec` がある macOS で、Mock のみを有効にした一時 `t3d` を起動する。Ego Lite でスレッドを開き、次のメッセージを送る。

````text
分数は $frac(a, b)$ です。

$ sum_(k=1)^n k = frac(n(n+1), 2) $

```typst
= 見出し
本文と $sqrt(x)$
```
````

文中の分数、別行の数式、Typst コードブロックの1ページ目が表示される。コード欄には原文があり、コピー操作を利用できる。ページを再読み込みすると同じ表示に戻る。価格の `$5`、インラインコード、通常のコードブロックはそのまま読める。構文エラーやコンパイラー未導入の場合は原文を表示する。

API の入力上限は16 KiB。コンパイラーは一時プロジェクト内で、ネットワークへのアクセスを禁止して実行する。

```sh
cargo test --offline --locked -p t3-server --test http typst_rejects_blank_and_oversized_source
cargo test --offline --locked -p t3-server --test http typst_renders_source_with_an_empty_project_root -- --ignored
```
