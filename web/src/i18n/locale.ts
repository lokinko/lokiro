export type Locale = "zh" | "en";

export function detectInitialLocale(): Locale {
  if (typeof window === "undefined") return "zh";
  const saved = window.localStorage.getItem("lokiro-locale");
  if (saved === "zh" || saved === "en") return saved;
  return "zh";
}

let activeLocale: Locale = detectInitialLocale();

export function getCurrentLocale(): Locale {
  return activeLocale;
}

export function setActiveLocale(next: Locale): void {
  activeLocale = next;
}

export function tFor(locale: Locale, zh: string, en: string): string {
  return locale === "zh" ? zh : en;
}
