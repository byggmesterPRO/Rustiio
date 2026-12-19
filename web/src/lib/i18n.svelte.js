// Interface language: English only. Croatian strings stay in strings.js as data,
// but nothing selects them any more — no `auto` from the browser, no picker.
//
// Earlier `auto` meant "whatever the browser says": on a Croatian browser the whole
// UI came up in Croatian, and every screenshot differed. One language, everywhere.

import { dictionaries } from './strings.js'

export const i18n = $state({ lang: 'en', choice: 'en' })

/// Kept for callers that still pass a language (config, settings) — the answer is
/// always English, so the UI cannot drift between devices.
export function setLocale(_choice) {
  i18n.choice = 'en'
  i18n.lang = 'en'
  document.documentElement.lang = 'en'
}

export function t(path) {
  const parts = path.split('.')
  let value = dictionaries.en ?? dictionaries.hr
  for (const part of parts) {
    value = value?.[part]
    if (value === undefined) return path
  }
  return value
}

export const languages = [{ id: 'en', label: () => 'English' }]
