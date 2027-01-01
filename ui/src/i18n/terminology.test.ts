import { describe, it, expect } from 'vitest';

import ja from '../../locales/ja.json';

type Bundle = { [key: string]: string | Bundle };

const RETIRED: { term: RegExp; use: string }[] = [
  { term: /部屋/, use: 'ルーム' },
  { term: /(?<!ベータ|正式|最新|コマンドライン)版/, use: 'バージョン' },
  { term: /退出/, use: '退室' },
  { term: /頼[まみむめん]/, use: '依頼' },
  { term: /ジッタ(?!ー)/, use: 'ジッター' },
  { term: /ジッターバッファ/, use: '受信バッファ' },
  { term: /オーディオバッファ/, use: 'バッファサイズ' },
  { term: /その機器/, use: 'そのデバイス' },
  { term: /繋/, use: 'つな' },
  { term: /WiFi/, use: 'Wi-Fi' },
  { term: /ヘッドフォン/, use: 'ヘッドホン' },
  { term: /ドライバ(?!ー)/, use: 'ドライバー' },
  { term: /デフォルト/, use: '既定' },
  { term: /samples/, use: 'サンプル' },
  { term: /(?<!ゼロ)レイテンシ/, use: '遅延' },
];

function entries(bundle: Bundle, prefix = ''): [string, string][] {
  return Object.entries(bundle).flatMap(([key, value]): [string, string][] =>
    typeof value === 'string' ? [[`${prefix}${key}`, value]] : entries(value, `${prefix}${key}.`)
  );
}

describe('日本語の画面の呼び名', () => {
  it('ja.json の文言に使わない呼び名があるとき、キーと言い換え先を挙げて失敗すること', () => {
    const found = entries(ja as Bundle).flatMap(([key, value]) => {
      const text = value.replace(/\{\{[^}]*\}\}/g, '');
      return RETIRED.filter(({ term }) => term.test(text)).map(({ use }) => `${key}: 「${value}」 → ${use}`);
    });

    expect(found).toEqual([]);
  });
});
