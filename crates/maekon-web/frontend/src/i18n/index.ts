// i18n setup
import i18n from 'i18next'
import LanguageDetector from 'i18next-browser-languagedetector'
import { initReactI18next } from 'react-i18next'
import { liveQuote } from './liveQuote'
import en from './locales/en.json'
import es from './locales/es.json'
import ja from './locales/ja.json'
import ko from './locales/ko.json'
import zhCN from './locales/zh-CN.json'
import { priceCell } from './priceCell'
import { quoteSource } from './quoteSource'

// The desktop policy diagnostic is an optional namespace. No provider URL
// or organization-specific host name is part of the user-facing copy.
type HostPolicyMessages = Record<'blocked' | 'ocr' | 'llm' | 'stt' | 'embedding', string>
export const resources = {
  ko: {
    translation: ko,
    quoteSource: quoteSource.ko,
    liveQuote: liveQuote.ko,
    priceCell: priceCell.ko,
    managedAi: {
      blocked:
        '다음 기능은 전송 대상이 조직의 허용 목록에 없거나 외부 CLI의 대상 호스트를 확인할 수 없어 차단됩니다. 관리자가 허용한 호스트를 직접 설정하세요.',
      ocr: '문자 인식 (OCR)',
      llm: '언어 모델 (LLM)',
      stt: '클라우드 음성 인식 (STT)',
      embedding: '임베딩',
    },
  },
  en: {
    translation: en,
    quoteSource: quoteSource.en,
    liveQuote: liveQuote.en,
    priceCell: priceCell.en,
    managedAi: {
      blocked:
        'These features are blocked because the destination is outside your organization’s allowlist or the host used by an external CLI cannot be verified. Choose a permitted host directly.',
      ocr: 'Text recognition (OCR)',
      llm: 'Language model (LLM)',
      stt: 'Cloud speech recognition (STT)',
      embedding: 'Embeddings',
    },
  },
  ja: {
    translation: ja,
    quoteSource: quoteSource.ja,
    liveQuote: liveQuote.ja,
    priceCell: priceCell.ja,
    managedAi: {
      blocked:
        '次の機能は送信先が組織の許可リストにないか、外部 CLI の送信先を確認できないためブロックされます。許可されたホストを直接設定してください。',
      ocr: '文字認識 (OCR)',
      llm: '言語モデル (LLM)',
      stt: 'クラウド音声認識 (STT)',
      embedding: '埋め込み',
    },
  },
  'zh-CN': {
    translation: zhCN,
    quoteSource: quoteSource['zh-CN'],
    liveQuote: liveQuote['zh-CN'],
    priceCell: priceCell['zh-CN'],
    managedAi: {
      blocked:
        '以下功能的目标主机不在组织的允许列表中，或无法验证外部 CLI 的目标主机，因此请求被阻止。请直接设置获准的主机。',
      ocr: '文字识别 (OCR)',
      llm: '语言模型 (LLM)',
      stt: '云端语音识别 (STT)',
      embedding: '嵌入向量',
    },
  },
  es: {
    translation: es,
    quoteSource: quoteSource.es,
    liveQuote: liveQuote.es,
    priceCell: priceCell.es,
    managedAi: {
      blocked:
        'Estas funciones están bloqueadas porque el destino no figura en la lista de servidores permitidos de tu organización o no se puede verificar el destino de la CLI externa. Configura directamente un servidor autorizado.',
      ocr: 'Reconocimiento de texto (OCR)',
      llm: 'Modelo de lenguaje (LLM)',
      stt: 'Reconocimiento de voz en la nube (STT)',
      embedding: 'Vectores de representación',
    },
  },
} satisfies Record<
  SupportedLanguageCode,
  {
    translation: object
    managedAi: HostPolicyMessages
    quoteSource: object
    liveQuote: object
    priceCell: object
  }
>

// #13749: a Chinese tag other than 'zh-CN' ('zh-TW', 'zh-Hant-TW', bare 'zh').
// None of them has a bundle.
const isChineseWithoutBundle = (code: string) => /^zh(-|$)/i.test(code) && code.toLowerCase() !== 'zh-cn'

i18n
  .use(LanguageDetector)
  .use(initReactI18next)
  .init({
    resources,
    ns: ['translation', 'managedAi', 'quoteSource', 'liveQuote', 'priceCell'],
    fallbackLng: 'en',
    supportedLngs: ['ko', 'en', 'ja', 'zh-CN', 'zh', 'es'],
    // #8058 P2-5: map a region-suffixed OS language to its supported base
    // (e.g. 'ko-KR' -> 'ko', 'ja-JP' -> 'ja', 'en-US' -> 'en'). Without this,
    // navigator values like 'ko-KR' miss `supportedLngs` and fall through to the
    // English fallback, defeating OS-language detection.
    // #13749: with this option i18next strips the region from every code before
    // it looks the code up in `supportedLngs`, 'zh-CN' included: it looks for
    // 'zh'. The 'zh' entry above is what admits 'zh-CN'; it is not a sixth
    // locale (resources stay under 'zh-CN'). Without it i18next drops 'zh-CN'
    // from the lookup chain and the whole app renders the English fallback.
    // 'zh-CN' stays listed so that it still resolves if this option is turned off.
    nonExplicitSupportedLngs: true,

    detection: {
      // Explicit user choice (localStorage) always wins; on first run — before any
      // choice is stored — fall back to the OS/browser language via 'navigator'
      // (#8058 P2-5). Previously only 'localStorage' was consulted, so a fresh
      // install was pinned to English regardless of OS locale, inconsistent with
      // the theme surface which already honors OS `prefers-color-scheme`.
      order: ['localStorage', 'navigator'],
      lookupLocalStorage: 'maekon-language',
      caches: ['localStorage'],
      // #13749: the 'zh' entry in `supportedLngs` admits every Chinese tag, not
      // only 'zh-CN'. Detection would stop at 'zh-TW' and render the English
      // fallback instead of going on to the user's next language
      // (['zh-TW', 'ko-KR'] is Korean). An empty code matches nothing, so
      // i18next moves on.
      convertDetectedLanguage: (code: string) => (isChineseWithoutBundle(code) ? '' : code),
    },

    interpolation: {
      escapeValue: false, // React handles escaping
    },

    react: {
      useSuspense: false, // Used without SSR
    },
  })

export default i18n

export type SupportedLanguageCode = 'ko' | 'en' | 'ja' | 'zh-CN' | 'es'

// Language change helper
export const changeLanguage = (lng: SupportedLanguageCode) => {
  i18n.changeLanguage(lng)
  localStorage.setItem('maekon-language', lng)
}

// Get current language: the locale whose resources are on screen.
// #13749: `i18n.language` keeps the detected tag ('ko-KR'), which is not one of
// the selectable codes, so the language selector showed English for it.
export const getCurrentLanguage = (): SupportedLanguageCode => {
  const lng = i18n.resolvedLanguage
  return (['ko', 'en', 'ja', 'zh-CN', 'es'] as const).includes(lng as SupportedLanguageCode)
    ? (lng as SupportedLanguageCode)
    : 'en'
}

// Supported language list
export const supportedLanguages = [
  { code: 'en', name: 'English' },
  { code: 'ko', name: '한국어' },
  { code: 'ja', name: '日本語' },
  { code: 'zh-CN', name: '简体中文' },
  { code: 'es', name: 'Español' },
] as const
