import React, { createContext, useContext, useEffect, useState } from 'react';
import {
  SUPPORTED_LANGUAGES,
  isSupportedLanguage,
  translate,
  type LanguageCode,
  type TranslationKey,
} from './i18nData';

const STORAGE_KEY = 'helm.ui.language';

interface I18nContextValue {
  language: LanguageCode;
  setLanguage: (lang: LanguageCode) => void;
  t: (key: TranslationKey) => string;
}

const Ctx = createContext<I18nContextValue>({
  language: 'en',
  setLanguage: () => {},
  t: (key) => translate('en', key),
});

export function I18nProvider({ children }: { children: React.ReactNode }) {
  const [language, setLanguageState] = useState<LanguageCode>(() => {
    try {
      const saved = localStorage.getItem(STORAGE_KEY);
      if (isSupportedLanguage(saved)) return saved;
    } catch {
      // storage blocked
    }
    return 'en';
  });

  useEffect(() => {
    document.documentElement.lang = language;
  }, [language]);

  const setLanguage = (next: LanguageCode) => {
    setLanguageState(next);
    document.documentElement.lang = next;
    try {
      localStorage.setItem(STORAGE_KEY, next);
    } catch {
      // session only
    }
  };

  return (
    <Ctx.Provider
      value={{
        language,
        setLanguage,
        t: (key) => translate(language, key),
      }}
    >
      {children}
    </Ctx.Provider>
  );
}

export function useI18n() {
  return useContext(Ctx);
}

export function LanguagePicker({ onChanged }: { onChanged?: (lang: LanguageCode) => void }) {
  const { language, setLanguage, t } = useI18n();
  return (
    <label className="flex flex-wrap gap-3 items-center justify-between text-xs p-4">
      <div>
        <div className="font-medium text-slate-200">{t('settings.language')}</div>
        <div className="text-[11px] text-slate-400 mt-0.5">{t('settings.languageHint')}</div>
      </div>
      <select
        aria-label={t('settings.language')}
        className="rounded-lg border border-slate-700 bg-field px-3 py-2 text-slate-100"
        value={language}
        onChange={(e) => {
          const next = e.target.value;
          if (isSupportedLanguage(next)) {
            setLanguage(next);
            onChanged?.(next);
          }
        }}
      >
        {SUPPORTED_LANGUAGES.map((l) => (
          <option key={l.code} value={l.code}>
            {l.nativeLabel} ({l.label})
          </option>
        ))}
      </select>
    </label>
  );
}
