import test from 'node:test';
import assert from 'node:assert/strict';
import {
  SUPPORTED_LANGUAGES,
  TRANSLATIONS,
  isSupportedLanguage,
  translate,
} from '../src/lib/i18nData.ts';

test('supports all 9 languages with complete key parity against English', () => {
  assert.equal(SUPPORTED_LANGUAGES.length, 9);
  const enKeys = Object.keys(TRANSLATIONS.en).sort();
  for (const { code } of SUPPORTED_LANGUAGES) {
    assert.ok(isSupportedLanguage(code));
    assert.deepEqual(Object.keys(TRANSLATIONS[code]).sort(), enKeys, `Missing keys in ${code}`);
    for (const k of enKeys) {
      assert.ok(TRANSLATIONS[code][k].trim().length > 0, `Empty translation ${code}.${k}`);
    }
  }
  assert.equal(isSupportedLanguage('xx'), false);
  assert.equal(isSupportedLanguage(null), false);
});

test('translate returns localized navigation and status labels', () => {
  assert.equal(translate('en', 'nav.libraries'), 'Libraries');
  assert.equal(translate('es', 'nav.libraries'), 'Bibliotecas');
  assert.equal(translate('fr', 'nav.dashboard'), 'Tableau de bord');
  assert.equal(translate('de', 'nav.reports'), 'Aufträge & Protokolle');
  assert.equal(translate('ja', 'nav.analytics'), '分析');
  assert.equal(translate('zh', 'nav.settings'), '系统');
});
