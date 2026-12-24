import type { SupportedLanguageCode } from './index'

const en = {
  offer: 'Read-only price guidance is off',
  files: 'Reopen the saved request and quote to verify this unit price in the current Maekon review window.',
  rights: 'No screen capture, microphone, external input or file changes. Nothing is sent.',
  limits:
    'Ends after 60 seconds without a recheck, at most 5 minutes after review. Switch windows or press Esc to stop.',
  deny: 'Decline guidance',
  start: 'Start read-only guidance',
  checking: 'Checking both saved files…',
  active: 'Read-only guidance is on',
  refresh: 'Recheck unit price',
  stop: 'Stop guidance',
  remaining: 'Idle timeout in {{seconds}} s',
}

/** These strings are outside locales/*.json, so this type checks that a key exists. */
export type LiveQuoteKey = keyof typeof en

export const liveQuote = {
  en,
  ko: {
    offer: '읽기 전용 단가 안내가 꺼져 있습니다',
    files: '저장된 품의서와 견적서를 다시 읽어 이 Maekon 검토 창에서 공급단가를 확인합니다.',
    rights: '화면 캡처, 마이크 사용, 외부 입력, 파일 변경, 전송은 없습니다.',
    limits:
      '단가를 다시 확인하지 않으면 60초 후, 늦어도 검토 후 5분에 종료됩니다. 창을 전환하거나 Esc를 눌러 중지할 수 있습니다.',
    deny: '안내 거절',
    start: '읽기 전용 안내 시작',
    checking: '두 저장본을 확인하고 있습니다.',
    active: '읽기 전용 단가 안내 중',
    refresh: '단가 다시 확인',
    stop: '안내 중지',
    remaining: '유휴 만료까지 {{seconds}}초',
  },
  ja: {
    offer: '読み取り専用の単価案内はオフです',
    files: '保存済みの購入申請書と見積書を再度読み込み、この Maekon の確認画面で単価を検証します。',
    rights: '画面の取得、マイクの使用、外部入力、ファイルの変更や送信は行いません。',
    limits: '再確認がなければ60秒後、最長でも検証から5分で終了します。ウィンドウの切り替えか Esc で停止できます。',
    deny: '案内を辞退',
    start: '読み取り専用の案内を開始',
    checking: '保存済みの両方のファイルを確認中です。',
    active: '読み取り専用の単価案内中',
    refresh: '単価を再確認',
    stop: '案内を停止',
    remaining: '操作がなければあと{{seconds}}秒で終了',
  },
  es: {
    offer: 'Guía de precios de solo lectura desactivada',
    files:
      'Vuelve a abrir la solicitud y la oferta guardadas para comprobar el precio unitario en esta ventana de revisión de Maekon.',
    rights: 'Sin capturas de pantalla, micrófono, entradas externas, cambios en archivos ni envíos.',
    limits:
      'Finaliza tras 60 segundos sin volver a comprobar el precio o 5 minutos después de la revisión. Cambia de ventana o pulsa Esc para detenerla.',
    deny: 'Rechazar la guía',
    start: 'Iniciar guía de solo lectura',
    checking: 'Comprobando ambos archivos guardados…',
    active: 'Guía de precios de solo lectura activa',
    refresh: 'Volver a comprobar el precio',
    stop: 'Detener la guía',
    remaining: 'Caduca por inactividad en {{seconds}} s',
  },
  'zh-CN': {
    offer: '只读单价指引已关闭',
    files: '重新读取已保存的采购申请和报价单，仅在当前 Maekon 审核窗口中核对单价。',
    rights: '不会截屏、使用麦克风、向外部应用输入、修改文件或发送数据。',
    limits: '60 秒内未重新核对或审核后满 5 分钟即结束。切换窗口或按 Esc 可停止。',
    deny: '拒绝指引',
    start: '开始只读指引',
    checking: '正在检查两个已保存的文件…',
    active: '只读单价指引已开启',
    refresh: '重新核对单价',
    stop: '停止指引',
    remaining: '闲置 {{seconds}} 秒后到期',
  },
} satisfies Record<SupportedLanguageCode, Record<LiveQuoteKey, string>>
