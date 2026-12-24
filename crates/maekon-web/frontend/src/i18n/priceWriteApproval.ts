import i18n, { type SupportedLanguageCode } from './index'

const en = {
  title: 'Confirm one-cell unit-price write',
  badge: 'One-time approval',
  diffSummary:
    'Quote {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}} → {{monthLabel}} · {{itemCode}} · {{columnHeading}} · Empty → {{priceDisplay}}',
  sourceLabel: 'Reviewed quote source',
  sourceDetail: 'Quote {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}}',
  targetLabel: 'Target empty cell',
  targetDetail: '{{monthLabel}} · {{itemCode}} · {{columnHeading}} · Empty → {{priceDisplay}}',
  noSaveNotice:
    'Approving fills only this one empty cell once. Maekon never saves, submits, or transmits the external form.',
  defaultDenyHint:
    'Initial focus stays on Deny. Pressing Escape, closing this dialog, or waiting {{seconds}}s denies automatically with zero tickets issued.',
  uiCountdown: 'UI auto-deny in {{seconds}}s',
  ticketTtlSeparation:
    'UI confirmation closes in {{uiSeconds}}s; after approval, the one-time ticket expires separately within {{ticketSeconds}}s (or earlier if the session or reviewed file expires).',
  denyButton: 'Deny',
  reselectButton: 'Select again',
  approveButton: 'Approve one cell',
  verifyingButton: 'Re-checking target…',
  statusProposed: 'Awaiting explicit approval. No execution ticket has been issued.',
  statusCancelled: 'Approval denied or cancelled. Zero execution tickets remain active.',
  statusReselect: 'Previous proposal discarded. Choose the target cell again.',
  statusUiExpired: 'Confirmation window expired after 30 seconds without response. No ticket was issued.',
  statusTicketExpired: 'The one-time approval ticket or its underlying quote/session evidence expired before use.',
  statusApproved: 'One-time approval bound to turn #{{turn}} (expires in {{seconds}}s).',
  errorSubmit: 'Target changed or verification failed ({{reason}}). Review the cell and select again.',
}

export type PriceWriteApprovalKey = keyof typeof en

export const priceWriteApproval = {
  en,
  ko: {
    title: '단가 한 칸 입력 승인 확인',
    badge: '일회용 승인',
    diffSummary:
      '견적 {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}} → {{monthLabel}} · {{itemCode}} · {{columnHeading}} · 빈칸 → {{priceDisplay}}',
    sourceLabel: '검산된 견적 원본',
    sourceDetail: '견적 {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}}',
    targetLabel: '대상 빈 단가 칸',
    targetDetail: '{{monthLabel}} · {{itemCode}} · {{columnHeading}} · 빈칸 → {{priceDisplay}}',
    noSaveNotice: '승인해도 지정한 빈칸 한 곳에만 값을 넣으며, 저장·제출·외부 전송은 하지 않습니다.',
    defaultDenyHint:
      '첫 초점은 거절 버튼에 놓입니다. Esc, 창 닫기, {{seconds}}초 무응답은 모두 자동 거절되며 승인 티켓은 0개입니다.',
    uiCountdown: '{{seconds}}초 뒤 자동 거절',
    ticketTtlSeparation:
      '확인 창 응답 제한({{uiSeconds}}초)과 승인 후 일회용 티켓 만료({{ticketSeconds}}초, 세션·원본 만료 시 더 일찍 종료)는 별도로 적용됩니다.',
    denyButton: '거절',
    reselectButton: '다시 선택',
    approveButton: '승인',
    verifyingButton: '외부 대상 재확인 중…',
    statusProposed: '명시적 승인을 기다리고 있습니다. 아직 발급된 실행 티켓이 없습니다.',
    statusCancelled: '승인이 거절되거나 취소되어 활성 티켓이 폐기되었습니다.',
    statusReselect: '이전 제안을 폐기했습니다. 대상 칸을 다시 선택하세요.',
    statusUiExpired: '30초 동안 응답이 없어 자동 거절되었으며 티켓은 발급되지 않았습니다.',
    statusTicketExpired: '사용 전 일회용 승인 티켓 또는 원본·세션 유효 시간이 만료되었습니다.',
    statusApproved: '정정 차례 #{{turn}}에 결속된 일회용 승인이 발급되었습니다 ({{seconds}}초 내 유효).',
    errorSubmit: '대상 상태가 바뀌었거나 재검증에 실패했습니다 ({{reason}}). 다시 선택해 주세요.',
  },
  ja: {
    title: '単価1セル入力の承認確認',
    badge: '1回限り承認',
    diffSummary:
      '見積 {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}} → {{monthLabel}} · {{itemCode}} · {{columnHeading}} · 空欄 → {{priceDisplay}}',
    sourceLabel: '検算済み見積元',
    sourceDetail: '見積 {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}}',
    targetLabel: '対象の空欄セル',
    targetDetail: '{{monthLabel}} · {{itemCode}} · {{columnHeading}} · 空欄 → {{priceDisplay}}',
    noSaveNotice: '承認してもこの空欄1セルのみに1回入力し、保存・送信は一切行いません。',
    defaultDenyHint:
      '初期フォーカスは拒否にあります。Esc・閉じる・{{seconds}}秒無応答で自動拒否され、チケットは0件です。',
    uiCountdown: '{{seconds}}秒後に自動拒否',
    ticketTtlSeparation:
      '確認画面の制限時間（{{uiSeconds}}秒）と承認後チケット有効期限（{{ticketSeconds}}秒、元資料期限で短縮）は別々に管理されます。',
    denyButton: '拒否',
    reselectButton: '再選択',
    approveButton: '承認',
    verifyingButton: '対象を再確認中…',
    statusProposed: '明示的な承認を待っています。実行チケットは未発行です。',
    statusCancelled: '承認が拒否または取り消され、有効なチケットはありません。',
    statusReselect: '前の提案を破棄しました。セルを選び直してください。',
    statusUiExpired: '30秒間応答がなかったため自動拒否され、チケットは発行されませんでした。',
    statusTicketExpired: '使用前に1回限りチケットまたは元資料・セッションの期限が切れました。',
    statusApproved: '訂正順 #{{turn}} に紐づく1回限り承認を発行しました（残り{{seconds}}秒）。',
    errorSubmit: '対象が変更されたか再検証に失敗しました（{{reason}}）。再選択してください。',
  },
  es: {
    title: 'Confirmar escritura única de precio unitario',
    badge: 'Aprobación única',
    diffSummary:
      'Cotización {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}} → {{monthLabel}} · {{itemCode}} · {{columnHeading}} · Vacío → {{priceDisplay}}',
    sourceLabel: 'Origen de cotización verificado',
    sourceDetail: 'Cotización {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}}',
    targetLabel: 'Celda vacía de destino',
    targetDetail: '{{monthLabel}} · {{itemCode}} · {{columnHeading}} · Vacío → {{priceDisplay}}',
    noSaveNotice: 'Aprobar completa solo esta celda vacía una vez. Maekon nunca guarda ni envía el formulario.',
    defaultDenyHint:
      'El foco inicial está en Rechazar. Esc, cerrar o {{seconds}}s sin respuesta rechazan automáticamente sin emitir tickets.',
    uiCountdown: 'Rechazo automático en {{seconds}}s',
    ticketTtlSeparation:
      'El límite del diálogo ({{uiSeconds}}s) es independiente del vencimiento del ticket tras aprobar ({{ticketSeconds}}s o antes si vence la sesión).',
    denyButton: 'Rechazar',
    reselectButton: 'Elegir de nuevo',
    approveButton: 'Aprobar',
    verifyingButton: 'Reverificando destino…',
    statusProposed: 'Esperando aprobación explícita. No se ha emitido ningún ticket.',
    statusCancelled: 'Aprobación rechazada o cancelada. Cero tickets activos.',
    statusReselect: 'Propuesta anterior descartada. Seleccione la celda nuevamente.',
    statusUiExpired: 'La ventana de confirmación venció tras 30 segundos sin respuesta. Cero tickets emitidos.',
    statusTicketExpired: 'El ticket único o la vigencia de la sesión/archivo venció antes de usarse.',
    statusApproved: 'Aprobación única vinculada al turno #{{turn}} (vence en {{seconds}}s).',
    errorSubmit: 'El destino cambió o falló la verificación ({{reason}}). Seleccione de nuevo.',
  },
  'zh-CN': {
    title: '确认单格单价写入审批',
    badge: '一次性批准',
    diffSummary:
      '报价 {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}} → {{monthLabel}} · {{itemCode}} · {{columnHeading}} · 空白 → {{priceDisplay}}',
    sourceLabel: '已核验报价来源',
    sourceDetail: '报价 {{quoteRevision}} · {{itemCode}} · {{priceWithUnit}}',
    targetLabel: '目标空白单价单元格',
    targetDetail: '{{monthLabel}} · {{itemCode}} · {{columnHeading}} · 空白 → {{priceDisplay}}',
    noSaveNotice: '批准后仅向该空白单元格写入一次，不会保存、提交或向外发送表单。',
    defaultDenyHint: '初始焦点位于拒绝按钮。按 Esc、关闭窗口或 {{seconds}} 秒无响应均自动拒绝且签发 0 张票据。',
    uiCountdown: '{{seconds}} 秒后自动拒绝',
    ticketTtlSeparation:
      '确认框限时（{{uiSeconds}} 秒）与批准后一次性票据有效期（{{ticketSeconds}} 秒，受会话与文件最短有效期约束）分别计算。',
    denyButton: '拒绝',
    reselectButton: '重新选择',
    approveButton: '批准',
    verifyingButton: '正在重新核验目标…',
    statusProposed: '等待明确批准，尚未签发任何执行票据。',
    statusCancelled: '已拒绝或取消批准，当前无有效执行票据。',
    statusReselect: '已作废上一提案，请重新选择目标单元格。',
    statusUiExpired: '30 秒内未响应已自动拒绝，未签发任何票据。',
    statusTicketExpired: '一次性批准票据或其依赖的会话/文件有效期已在使用前过期。',
    statusApproved: '已签发绑定至修正轮次 #{{turn}} 的一次性批准（{{seconds}} 秒内有效）。',
    errorSubmit: '目标已变更或重新核验失败（{{reason}}），请重新选择。',
  },
} satisfies Record<SupportedLanguageCode, Record<PriceWriteApprovalKey, string>>

const codes: readonly SupportedLanguageCode[] = ['en', 'ko', 'ja', 'es', 'zh-CN']

export function ensurePriceWriteApprovalResources(): void {
  for (const code of codes) {
    if (!i18n.hasResourceBundle(code, 'priceWriteApproval')) {
      i18n.addResourceBundle(code, 'priceWriteApproval', priceWriteApproval[code], true, true)
    }
  }
}

ensurePriceWriteApprovalResources()
