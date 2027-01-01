# インストール

jamuruをインストールする方法を説明します。

## システム要件

### 対応OS

- Windows 10/11 (64-bit)
- macOS 11.0 (Big Sur) 以降
- Linux (Ubuntu 22.04, Fedora 38 等)
- Linux の 64bit ARM（aarch64 / arm64。NanoPi R3S など）: x86_64 と同じアプリ（AppImage・deb）とコマンドラインの `jamuru` がある（後述の「64bit ARM の Linux」）
- Linux の 32bit ARM（armv7 / armhf。NanoPi NEO、32bit OS の Raspberry Pi など）: アプリ（AppImage のみ。メモリの大きい機器向け）と、画面のないコマンドラインの `jamuru` の両方（後述の「32bit ARM の Linux」）

### ハードウェア要件

- オーディオインターフェース（ASIO/CoreAudio/ALSA対応）
- 安定したインターネット接続

> ASIO は Steinberg Media Technologies GmbH の商標です。jamuru は Steinberg と提携・承認の関係にありません。

## インストール方法

### Homebrew（macOS）

Homebrew を使っているなら cask で入れられます。いま配っているのはベータ版（`jamuru@beta`）だけで、正式版（`jamuru`）はまだ出ていません（`brew install --cask koedame/tap/jamuru` は、最初の正式版が出てから使えます）。

```bash
brew install --cask koedame/tap/jamuru@beta
```

更新はアプリが自分で行います（後述の「自動更新」）。`brew upgrade --cask jamuru@beta` でも更新できます。削除は `brew uninstall --cask jamuru@beta`（設定ファイルごと消すなら `brew uninstall --zap --cask jamuru@beta`）。

Homebrew はダウンロードしたものに Gatekeeper の隔離属性を付けます。付いたままだと公証なしのアプリは 「"jamuru.app" is damaged and can't be opened.」で開けないため、cask 側でインストール後に属性を外しています。そのため brew で入れた場合は下の「署名なしアプリの警告」の手順は要りません。
cask が指すのは [GitHub Releases](https://github.com/koedame/jamuru-client/releases) に公開済みのタグで、リリースのたびに自動更新されます。

#### ベータ版と正式版

動作を確かめたい変更ごとにベータ版（`v0.2.0-beta.7` のようなタグ）を作り、`jamuru@beta` として配っています。正式版が出たあとも、`brew install --cask koedame/tap/jamuru` や `brew upgrade` でベータ版が入ることはなく、正式版を使う人は何もしなくて構いません。

正式版とベータ版は同じ `jamuru.app` を入れるため同時には入れられません。正式版が出て、ベータ版から戻すときは `brew uninstall --cask jamuru@beta` のあとで `brew install --cask koedame/tap/jamuru` を実行してください。

### 自動更新

新しい正式版が出ると、jamuru が自分で入れ替えます。操作は要りません。

- 起動すると、画面を開く前に新しいバージョンが出ていないかを GitHub から確かめます。あれば、ダウンロードして署名を確かめ、入れて、新しいバージョンで開き直します。そのあとも 6 時間おきに確かめます。
- 確かめるのに時間がかかったときと、新しいバージョンを入れるときは、小さな窓に進み具合が出ます。急ぐときは「待たずに開く」を押すと、更新をやめてすぐ開きます（入れ始めたあとは、終わるまで待ちます）。招待リンクから開いたときは、確かめずにすぐ開きます。
- **入れたバージョンがうまく起動しなかったときは、前のバージョンに戻ります。** 入れる前に前のバージョンを写して残しておき、新しいバージョンの画面が出て落ち着くまで見届けます。起動しない・すぐ落ちる・固まる、のどれでも、前のバージョンを元どおりに戻して開き直し、そのバージョンは自分では入れ直しません（メニューや設定の「アップデートを確認」からなら入れられます）。
- **セッションの途中では入れません。** セッションを抜けたあとに入れます。入れているあいだにルームに入ったときは、再起動は退室まで待ちます（設定の「アップデートを確認」から入れた場合も同じです）。Windows では入れると同時にアプリが終了するので、入れ終わるまでルームに入れません。
- ベータ版も自動更新されます。次のベータ版が出るとそれに、同じバージョンの正式版が出たときは正式版に更新されます。beta.17 までのベータ版は自動更新の取得先が正しくなかったので、一度だけ `brew upgrade --cask jamuru@beta` などで入れ替えてください。
- 自動更新に対応するのは、Windows の `.exe`（`-setup.exe`）、macOS、Linux の AppImage です。Windows の `.msi`（全ユーザー向けで、管理者権限なしには入れ替えられません）と Linux の `.deb` は自動更新しません。この 2 つは、新しいバージョンが出ていないかだけを確かめ、出ていれば画面の上に「新しいバージョンが出ています。入れ直してください」と出します。出たら、新しいバージョンを入れ直してください（`.msi` は管理者権限で）。
- 自分でビルドしたアプリは、自動更新しません。

自動更新を待たずに確かめたいときは、メニューの「アップデートを確認…」（macOS は jamuru メニュー、Windows と Linux は「ヘルプ」）か、設定の「アプリについて」の「アップデートを確認」を押します。実行中のバージョンも、設定の「アプリについて」で見られます。新しいバージョンが見つかったら「更新して再起動」で入れられます（自動更新に対応する形で入れたときだけ）。ルームの中にいるあいだは、音が切れるので入れられません。`auto_update = false` にしていても確認できます。

止めるときは、設定ファイル `config.toml` に次の 1 行を足します。設定画面には出しません。

```toml
auto_update = false
```

`config.toml` の場所は [トラブルシューティング](./troubleshooting.md) を参照してください。

#### 旧名 jamjam のバージョンから更新した場合

アプリの名前を jamjam から jamuru に変えたため、設定の置き場も `jamjam` から `jamuru` のフォルダに変わりました。旧名のバージョンの設定・端末の鍵・同意の記録は引き継がれないので、更新後の最初の起動で同意の画面がもう一度出て、端末の ID も新しくなります。旧名のフォルダは使われなくなります。不要なら削除して構いません。

- Linux: `~/.config/jamjam`
- macOS: `~/Library/Application Support/jamjam`
- Windows: `%APPDATA%\jamjam`

### リリースビルドからのインストール

1. [GitHub Releases](https://github.com/koedame/jamuru-client/releases) から最新版をダウンロード
2. 各プラットフォーム用のインストーラを実行:
   - Windows: `.exe`（自動更新する）または `.msi`（全ユーザー向け・自動更新しない）
   - macOS: `.dmg`
   - Linux: `.AppImage` または `.deb`

ダウンロードしたファイルが壊れていない・このリポジトリの GitHub Actions で作られたものだと確かめたいときは、同じリリースの `SHA256SUMS` を同じフォルダに置いて `sha256sum -c --ignore-missing SHA256SUMS`（Windows の PowerShell は `(Get-FileHash <ファイル>).Hash` を `SHA256SUMS` の行と見比べる）を実行するか、[GitHub CLI](https://cli.github.com/) で `gh attestation verify <ファイル> --repo koedame/jamuru-client` を実行します。`.sig` ファイルはアプリの自動更新が使うもので、手で確かめる必要はありません。

> [!CAUTION]
> **署名なしアプリの警告について**
> 現在配布しているビルドはコード署名されていないため、OSのセキュリティ機能により警告が表示されます。
> 以下の手順で起動できます。

#### Windows での起動方法

Windows Defender SmartScreen の警告が表示された場合:

1. 「詳細情報」をクリック
2. 「実行」ボタンをクリック

#### Windows のコマンドライン

画面のないコマンドラインの `jamuru`（64bit Windows 用）も配っています。画面を開かずに使いたいとき・計測に使いたいときの入れ方です。

1. [GitHub Releases](https://github.com/koedame/jamuru-client/releases) から `jamuru-cli-windows-x64.zip` と `jamuru-cli-windows-x64.zip.sha256` をダウンロード
2. PowerShell で同じフォルダに移り、checksum を確かめる（`True` と出れば一致）: `(Get-FileHash .\jamuru-cli-windows-x64.zip).Hash -eq (Get-Content .\jamuru-cli-windows-x64.zip.sha256).Split(' ')[0]`
3. 展開して実行: `Expand-Archive .\jamuru-cli-windows-x64.zip -DestinationPath . ; .\jamuru-cli-windows-x64\jamuru.exe --help`

署名はなく、自動更新もしません。新しいバージョンが出たら、同じ手順で入れ直してください。

#### macOS での起動方法

初回起動時に「"jamuru.app"は開かれませんでした。Appleは"jamuru.app"にMacに損害を与えたり
プライバシーを侵害する可能性のあるマルウェアが含まれていないことを確認できませんでした。」と
表示された場合（このダイアログを閉じるボタンしかなく、ここからは開けません）:

1. **システム設定** → **プライバシーとセキュリティ**
2. 「jamuruは開発元を確認できないため、使用がブロックされました」の横にある「このまま開く」をクリック

macOS 14 (Sonoma) 以前では、Finder でアプリケーションを右クリック（または Control + クリック）して
「開く」を選ぶ方法も使えます。**macOS 15 (Sequoia) 以降ではこの右クリックからの手順は廃止されており、
上記のシステム設定からの許可が唯一の方法です。**

#### Linux での起動方法

AppImage の場合、実行権限を付与してから起動:

```bash
chmod +x jamuru_*.AppImage
./jamuru_*.AppImage
```

#### 64bit ARM の Linux

NanoPi R3S のような 64bit ARM（aarch64 / arm64）の Linux 向けには、x86_64 と同じ形のアプリと、画面のないコマンドラインの `jamuru` を配っています。メモリは 2GB 以上を目安にしてください（アプリの画面は WebKitGTK を使うため、コマンドラインより多く使います）。

- アプリ: [GitHub Releases](https://github.com/koedame/jamuru-client/releases) の `jamuru_<バージョン>_aarch64.AppImage`（自動更新する）または `jamuru_<バージョン>_arm64.deb`（自動更新しない）。起動の手順は上の「Linux での起動方法」と同じです
- コマンドライン: `jamuru-cli-linux-aarch64.tar.gz` と `jamuru-cli-linux-aarch64.tar.gz.sha256` をダウンロードし、同じフォルダで `sha256sum -c jamuru-cli-linux-aarch64.tar.gz.sha256` を確かめてから、`tar xzf jamuru-cli-linux-aarch64.tar.gz && ./jamuru-cli-linux-aarch64/jamuru --help` で動かします。署名はなく、自動更新もしません。新しいバージョンが出たら、同じ手順で入れ直してください

どちらも glibc 2.35 以降（Ubuntu 22.04・Debian 12 相当以降）が要ります。音は ALSA で扱うので、コマンドラインには `libasound2` が要ります（Debian・Ubuntu 系は `sudo apt install libasound2`）。R3S には HDMI も音声端子もないため、音を出し入れするには USB のオーディオインターフェースを使ってください。

音の処理を優先して走らせるため、アプリは `rtkit` に実時間の優先度を要求します。デスクトップ向けの Linux には入っています。最小構成の Debian・Armbian では入っていないことがあり、その場合は通常の優先度で動くので、途切れが出るときは `sudo apt install rtkit` で入れてください。`.deb` は `rtkit` を推奨パッケージとして指定しているので、`apt` で入れれば一緒に入ります（`--no-install-recommends` を付けたときは除く）。

#### 32bit ARM の Linux

32bit ARM（armv7 / armhf。NanoPi NEO、32bit OS の Raspberry Pi など）の Linux 向けには、アプリ本体（AppImage）と、画面のないコマンドラインの `jamuru` の両方を配っています。アプリの画面は WebKitGTK を使うので、メモリの小さい機器（NanoPi NEO の 256〜512MB など）では重くなる見込みです（実機では確かめていません）。重いときは、コマンドラインの `jamuru` を使ってください。

アプリ本体は、[GitHub Releases](https://github.com/koedame/jamuru-client/releases) の `jamuru_*_armhf.AppImage` です（x86_64 の `amd64` と取り違えないでください）。入れ方は上の「Linux」の AppImage と同じで、自動で更新されます。32bit ARM 向けの `.deb` は配っていません。Debian 13・Ubuntu 24.04 の 32bit ARM では `libgtk-3-0` が `libgtk-3-0t64` に名前を変えており、Ubuntu 22.04 のライブラリで組んだ `.deb` は依存が満たせず入らないためです。AppImage は必要なライブラリを同梱しているので、どちらの OS でも動きます。

コマンドラインの `jamuru` は次の手順で入れます。

1. [GitHub Releases](https://github.com/koedame/jamuru-client/releases) から `jamuru-cli-linux-armv7.tar.gz` と `jamuru-cli-linux-armv7.tar.gz.sha256` をダウンロード
2. 同じフォルダで checksum を確かめる: `sha256sum -c jamuru-cli-linux-armv7.tar.gz.sha256`
3. 展開して実行: `tar xzf jamuru-cli-linux-armv7.tar.gz && ./jamuru-cli-linux-armv7/jamuru --help`

コマンドラインの `jamuru` は、音を ALSA で扱うので、`libasound2` が入っている必要があります（Debian・Ubuntu 系は `sudo apt install libasound2`）。glibc 2.35 以降（Ubuntu 22.04・Debian 12 相当以降）が要ります。署名はなく、自動更新もしません。新しいバージョンが出たら、同じ手順で入れ直してください。

#### 画面のない機器で使う

画面もキーボードも無い機器では、`jamuru serve` を動かして、同じ LAN のスマホのブラウザから操作できます。手順は [画面のない機器で使う](headless.md) にあります。

## 次のステップ

インストールが完了したら、[クイックスタート](quick-start.md)に進んでください。

> [!NOTE]
> **プライバシーについて**
> jamuruはP2P通信を使用するため、セッション参加者間でIPアドレスが共有されます。
> 詳細は[プライバシーとセキュリティ](privacy.md)をご確認ください。
