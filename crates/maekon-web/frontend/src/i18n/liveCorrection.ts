import i18n, { type SupportedLanguageCode } from './index'

const en = {
  title: 'Korean instruction & interruption control',
  turnBadge: 'Turn #{{turn}}',
  inputLabel: 'Type a guidance or target-correction instruction',
  inputPlaceholder: 'e.g. Show confirmed unit price for this month / Move to next cell',
  submitButton: 'Apply instruction',
  stopButton: 'Stop immediately',
  voiceStopActiveHint: 'Recording active: spoken "멈춰" (Stop), the Stop button, and Escape all cancel immediately.',
  voiceStopInactiveHint:
    'Voice stop is available only while push-to-talk recording is active. Keyboard input, Stop button, and Escape always work immediately.',
  explicitApprovalNotice:
    'Spoken or typed requests prepare guidance or a preview only. Actual cell input always requires explicit button approval.',
  statusPrePlan: 'Guidance ready ({{detail}}). Zero cell writes executed.',
  statusAwaitingApproval: 'Preview revision #{{revision}} ready for {{target}}. Awaiting explicit button approval.',
  statusHeldSuperseded: 'Pending execution held and prior approval invalidated while processing your newer turn.',
  statusAmbiguousOnce: 'Target is ambiguous ({{reason}}). Please select one cell directly; execution remains held.',
  statusSourceConflict:
    'Spoken number or unit conflicts with the reviewed quote ({{reason}}). Reviewed quote values are preserved without conversion or input.',
  statusStopped: 'Stopped immediately. No new writes will start from earlier turns.',
  statusPostWriteIndeterminate:
    'A cell write may already have occurred before Stop. Check the target cell directly; nothing auto-resumes.',
}

export type LiveCorrectionKey = keyof typeof en

export const liveCorrection = {
  en,
  ko: {
    title: '한국어 지시 정정 및 즉시 중지 제어',
    turnBadge: '차례 #{{turn}}',
    inputLabel: '안내 또는 대상 정정 지시 입력',
    inputPlaceholder: '예: 이번 달 확정 단가 보여 줘 / 옆 칸으로',
    submitButton: '지시 반영',
    stopButton: '즉시 중지',
    voiceStopActiveHint: '녹음 활성 중: 음성 "멈춰", 중지 버튼, Esc 모두 즉시 실행을 보류·중지합니다.',
    voiceStopInactiveHint:
      '음성 중지는 누르고 말하기 녹음이 활성일 때만 가능합니다. 키보드 입력, 중지 버튼, Esc는 언제나 즉시 동작합니다.',
    explicitApprovalNotice:
      '음성·키보드 지시는 안내 또는 미리보기만 준비하며, 실제 칸 입력은 언제나 별도 명시 버튼 승인으로만 실행됩니다.',
    statusPrePlan: '안내 상태 ({{detail}}). 실행된 입력은 0회입니다.',
    statusAwaitingApproval: '제안 개정 #{{revision}} ({{target}}) 준비 완료. 명시적 버튼 승인을 기다립니다.',
    statusHeldSuperseded: '새 발화·정정이 시작되어 대기 중이던 실행을 보류하고 이전 승인을 무효화했습니다.',
    statusAmbiguousOnce: '지정한 대상이 유일하지 않습니다 ({{reason}}). 대상 칸을 다시 선택해 주세요.',
    statusSourceConflict:
      '말한 금액 또는 단위가 검산된 저장본과 충돌합니다 ({{reason}}). 원본 단가·단위는 변환하거나 덮어쓰지 않고 보류합니다.',
    statusStopped: '즉시 중지되었습니다. 이전 차례의 늦은 응답으로 새 쓰기가 시작되지 않습니다.',
    statusPostWriteIndeterminate:
      '중지 직전 입력이 이미 반영됐을 수 있습니다. 자동 재개하지 않으며 해당 칸을 직접 확인해야 합니다.',
  },
  ja: {
    title: '韓国語指示訂正・即時停止コントロール',
    turnBadge: '順番 #{{turn}}',
    inputLabel: '案内または対象訂正の指示を入力',
    inputPlaceholder: '例: 今月の確定単価を表示 / 隣のセルへ',
    submitButton: '指示を適用',
    stopButton: '即時停止',
    voiceStopActiveHint: '録音中: 音声停止、停止ボタン、Esc のいずれも直ちに停止します。',
    voiceStopInactiveHint: '音声での停止は録音中のみ有効です。キーボード入力、停止ボタン、Esc は常に即座に動作します。',
    explicitApprovalNotice:
      '音声やテキストは案内とプレビューのみを更新し、実際の入力には明示的な承認ボタンが必要です。',
    statusPrePlan: '案内準備完了（{{detail}}）。書込回数は0回です。',
    statusAwaitingApproval: '提案リビジョン #{{revision}}（{{target}}）の明示承認待ちです。',
    statusHeldSuperseded: '新しい発話・訂正により待機中の実行を保留し、以前の承認を無効化しました。',
    statusAmbiguousOnce: '対象が一意ではありません（{{reason}}）。セルを1つ選び直してください。',
    statusSourceConflict: '数値または単位が検算済み元データと競合しています（{{reason}}）。変換や書込は行いません。',
    statusStopped: '即時停止しました。前の順番から新しい書込は開始されません。',
    statusPostWriteIndeterminate: '停止直前に書込が反映された可能性があります。自動再開せずセルを確認してください。',
  },
  es: {
    title: 'Control de corrección e interrupción inmediata',
    turnBadge: 'Turno #{{turn}}',
    inputLabel: 'Escriba una instrucción de guía o corrección',
    inputPlaceholder: 'p. ej., Mostrar precio confirmado de este mes / Celda siguiente',
    submitButton: 'Aplicar instrucción',
    stopButton: 'Detener ahora',
    voiceStopActiveHint: 'Grabación activa: voz de parada, botón Detener y Escape cancelan de inmediato.',
    voiceStopInactiveHint:
      'La parada por voz solo funciona mientras la grabación está activa. El teclado, Detener y Escape funcionan siempre.',
    explicitApprovalNotice:
      'Las instrucciones solo preparan guía o vista previa; escribir requiere aprobación explícita con botón.',
    statusPrePlan: 'Guía lista ({{detail}}). Cero escrituras ejecutadas.',
    statusAwaitingApproval: 'Revisión #{{revision}} lista para {{target}}. Esperando aprobación explícita.',
    statusHeldSuperseded: 'Ejecución en espera retenida y aprobación previa invalidada por un turno más reciente.',
    statusAmbiguousOnce: 'El destino es ambiguo ({{reason}}). Seleccione una sola celda.',
    statusSourceConflict:
      'El número o unidad entra en conflicto con la cotización verificada ({{reason}}). No se convierte ni escribe.',
    statusStopped: 'Detenido de inmediato. Ningún turno anterior iniciará escrituras.',
    statusPostWriteIndeterminate:
      'Puede haberse escrito antes de Detener. Revise la celda directamente; nada se reanuda solo.',
  },
  'zh-CN': {
    title: '韩语指令修正与即时停止控制',
    turnBadge: '轮次 #{{turn}}',
    inputLabel: '输入引导或目标修正指令',
    inputPlaceholder: '例如：显示本月确定单价 / 移到旁边单元格',
    submitButton: '应用指令',
    stopButton: '立即停止',
    voiceStopActiveHint: '录音激活中：语音停止、停止按钮与 Esc 均立即取消待执行操作。',
    voiceStopInactiveHint: '语音停止仅在按住说话录音激活时可用；键盘输入、停止按钮与 Esc 始终立即生效。',
    explicitApprovalNotice: '语音或键盘指令仅准备引导或预览，实际写入始终需要单独点击批准按钮。',
    statusPrePlan: '引导就绪（{{detail}}），实际写入 0 次。',
    statusAwaitingApproval: '提案修订 #{{revision}}（{{target}}）已就绪，等待明确按钮批准。',
    statusHeldSuperseded: '检测到新发言或修正，已暂停待执行操作并作废先前批准。',
    statusAmbiguousOnce: '目标不唯一（{{reason}}），请重新指定单个单元格。',
    statusSourceConflict: '金额或单位与已核验报价冲突（{{reason}}），保留原值且不执行转换或写入。',
    statusStopped: '已立即停止，旧轮次的延迟响应不会触发任何新写入。',
    statusPostWriteIndeterminate: '停止前可能已发生写入，不会自动恢复，请直接核对对应单元格。',
  },
} satisfies Record<SupportedLanguageCode, Record<LiveCorrectionKey, string>>

const codes: readonly SupportedLanguageCode[] = ['en', 'ko', 'ja', 'es', 'zh-CN']

export function ensureLiveCorrectionResources(): void {
  for (const code of codes) {
    if (!i18n.hasResourceBundle(code, 'liveCorrection')) {
      i18n.addResourceBundle(code, 'liveCorrection', liveCorrection[code], true, true)
    }
  }
}

ensureLiveCorrectionResources()
