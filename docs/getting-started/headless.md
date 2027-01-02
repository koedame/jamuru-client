# 画面のない機器で使う

画面もキーボードも無い小さな Linux の機器（NanoPi や Raspberry Pi など）に USB のオーディオインターフェースを挿して、コマンドラインの `jamuru serve` を動かすと、機器が操作用のページを自分で配ります。**同じ LAN のスマホのブラウザでそのページを開いて**、次の操作ができます。

- ルームの作成・参加・退室
- 入力デバイス・出力デバイス・プリセットの選択（ルームに入る前）
- 参加者ごとの音量、入力音量、マスター音量、ミュート、モニタリング

コマンドラインの `jamuru` の入れ方は [インストール](installation.md) にあります。

## 起動する

```sh
jamuru serve --server <サーバーの URL>
```

起動すると、スマホで開く URL と接続コードが表示されます。

```text
Open this on a phone on the same network:
  http://192.168.1.20:7878/#code=AB23CD45
Access code: AB23-CD45
```

スマホのブラウザで URL を開きます。初めてのときは、利用規約への同意が要ります。

- 接続コードは機器の設定フォルダの `web_code` に保存するので、起動し直しても変わりません。変えるときは、このファイルを消してから起動し直します。
- 待ち受けるアドレスとポートは `0.0.0.0:7878` です。`--listen` で変えられます。

## 気をつけること

- **通信は暗号化していない HTTP です。** 同じ LAN の通信を覗ける人は、接続コードを読めます。家やスタジオなど信頼できる LAN で使い、インターネットには公開しないでください（ルーターのポートを開けないでください）。
- **ページを閉じても、機器は音を送り続けます。** 終わるときは「退室する」を押してください。
- ほかに誰もいないまま 10 分たつと、自動で退室します。
- 同じ設定の `jamuru` をもう 1 つ起動して同じルームに入れると、機器は退室して理由をページに出します。
- 機器の `jamuru serve` を止める（Ctrl+C・`systemctl stop`）と、退室してから終わります。

## 電源を入れたら自動で動かす（systemd）

`/etc/systemd/system/jamuru.service` を作ります。`User` には、ホームディレクトリがあり、`audio` グループに入っているユーザーを指定します。

```ini
[Unit]
Description=jamuru
After=network-online.target sound.target
Wants=network-online.target

[Service]
User=jamuru
ExecStart=/usr/local/bin/jamuru serve --server <サーバーの URL>
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl enable --now jamuru
journalctl -u jamuru    # URL と接続コードを読む
```
