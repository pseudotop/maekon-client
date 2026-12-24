import i18n, { type SupportedLanguageCode } from './index'

const en = {
  title: 'Post-write cell verification',
  unsavedBadge: 'External form unsaved',
  unsavedNotice:
    'The external form remains unsaved and unsubmitted. Review the cell directly in the target application before saving there.',
  noExternalUndoNotice: 'Maekon never auto-reverts or simulates a 5-second undo on an external form cell.',
  sourceLabel: 'Reviewed quote source',
  sourceValue: 'Quote {{quoteRevision}} · {{itemCode}} · {{expectedPrice}}',
  observedLabel: 'Independently observed target',
  observedEmpty: '{{targetSummary}} · Empty',
  observedValue: '{{targetSummary}} · {{observedDisplay}}',
  observedUnknown: '{{targetSummary}} · Unconfirmed',
  statusUnchangedNotAttempted: 'No external change was attempted. The target cell was left untouched.',
  statusUnchangedStillEmpty:
    'Write reported completion, but independent re-read still observed an empty cell. Not counted as completed.',
  statusPending: 'Independently re-reading the target cell (attempt {{attempts}} of {{maxAttempts}})…',
  statusMatchedPendingHuman:
    'Target cell matches the reviewed quote value. Confirm the result in the external window to complete this step.',
  statusMatchedHumanConfirmed: 'Target match and your manual confirmation have both been recorded.',
  statusMismatch:
    'Observed cell value or context does not match the approved quote ({{reason}}). Automatic retry and rollback are disabled.',
  indeterminateCheckCell: 'The value may have been entered. Check the cell directly.',
  confirmResultButton: 'Confirm result',
  confirmedBadge: 'User confirmed',
  inspectTargetButton: 'Inspect target',
  startOverButton: 'Start over',
}

export type PriceWriteVerificationKey = keyof typeof en

export const priceWriteVerification = {
  en,
  ko: {
    title: '단가 입력 결과 독립 재확인',
    unsavedBadge: '외부 화면 미저장',
    unsavedNotice: '외부 입력 화면은 아직 저장·제출되지 않은 상태입니다. 대상 앱에서 직접 확인한 뒤 저장하세요.',
    noExternalUndoNotice: '외부 앱에 반영된 칸에는 자동 원복이나 5초 되돌리기를 제공하지 않습니다.',
    sourceLabel: '검산된 견적 원본',
    sourceValue: '견적 {{quoteRevision}} · {{itemCode}} · {{expectedPrice}}',
    observedLabel: '독립 재조회 결과',
    observedEmpty: '{{targetSummary}} · 빈칸',
    observedValue: '{{targetSummary}} · {{observedDisplay}}',
    observedUnknown: '{{targetSummary}} · 관측 불가',
    statusUnchangedNotAttempted: '외부 칸 변경이 실행되지 않았으며 기존 상태가 그대로 유지되었습니다.',
    statusUnchangedStillEmpty: '쓰기 응답 뒤에도 실제 칸이 여전히 빈칸으로 관측되었습니다. 업무 완료로 세지 않습니다.',
    statusPending: '대상 칸을 독립적으로 다시 읽는 중입니다 ({{attempts}}/{{maxAttempts}}회)…',
    statusMatchedPendingHuman:
      '새 장면에서 대상 칸과 금액 일치가 확인되었습니다. 외부 창을 직접 확인한 뒤 결과 확인을 눌러 완료하세요.',
    statusMatchedHumanConfirmed: '대상 일치 검증과 사용자 최종 확인이 별도 사건으로 기록되었습니다.',
    statusMismatch:
      '관측된 값 또는 행·단위·버전이 승인한 원본과 일치하지 않습니다 ({{reason}}). 자동 재입력과 자동 원복은 수행하지 않습니다.',
    indeterminateCheckCell: '입력됐을 수 있습니다. 해당 칸을 확인하세요',
    confirmResultButton: '결과 확인',
    confirmedBadge: '사용자 확인 완료',
    inspectTargetButton: '대상 확인',
    startOverButton: '새로 시작',
  },
  ja: {
    title: '単価入力後の独立再確認',
    unsavedBadge: '外部フォーム未保存',
    unsavedNotice: '外部フォームは未保存・未送信のままです。対象アプリで直接確認してから保存してください。',
    noExternalUndoNotice: '外部セルへの入力に対して自動復元や5秒取り消しは提供されません。',
    sourceLabel: '検算済み見積元',
    sourceValue: '見積 {{quoteRevision}} · {{itemCode}} · {{expectedPrice}}',
    observedLabel: '独立再読取の結果',
    observedEmpty: '{{targetSummary}} · 空欄',
    observedValue: '{{targetSummary}} · {{observedDisplay}}',
    observedUnknown: '{{targetSummary}} · 確認不可',
    statusUnchangedNotAttempted: '外部セルへの変更は実行されず、元の状態が保たれています。',
    statusUnchangedStillEmpty: '書込応答後もセルが空欄のまま観測されました。完了には計上されません。',
    statusPending: '対象セルを独立して再読取しています（{{attempts}}/{{maxAttempts}}回）…',
    statusMatchedPendingHuman:
      '新しい画面で対象セルと金額の一致を確認しました。外部画面を目視確認して結果確認を押してください。',
    statusMatchedHumanConfirmed: '対象一致とユーザー最終確認が別イベントとして記録されました。',
    statusMismatch: '観測値または文脈が承認内容と一致しません（{{reason}}）。自動再入力や復元は行いません。',
    indeterminateCheckCell: '入力された可能性があります。該当セルを直接確認してください',
    confirmResultButton: '結果を確認',
    confirmedBadge: 'ユーザー確認済',
    inspectTargetButton: '対象を確認',
    startOverButton: '最初からやり直す',
  },
  es: {
    title: 'Verificación independiente tras escritura',
    unsavedBadge: 'Formulario externo sin guardar',
    unsavedNotice:
      'El formulario externo sigue sin guardarse ni enviarse. Revise la celda en la aplicación de destino antes de guardar.',
    noExternalUndoNotice: 'Maekon nunca revierte automáticamente ni ofrece deshacer de 5 segundos en celdas externas.',
    sourceLabel: 'Origen de cotización verificado',
    sourceValue: 'Cotización {{quoteRevision}} · {{itemCode}} · {{expectedPrice}}',
    observedLabel: 'Resultado observado independientemente',
    observedEmpty: '{{targetSummary}} · Vacío',
    observedValue: '{{targetSummary}} · {{observedDisplay}}',
    observedUnknown: '{{targetSummary}} · Sin confirmar',
    statusUnchangedNotAttempted: 'No se intentó ningún cambio externo. La celda permanece intacta.',
    statusUnchangedStillEmpty:
      'La escritura reportó éxito, pero la relectura observó la celda vacía. No cuenta como completado.',
    statusPending: 'Releyendo la celda de destino ({{attempts}} de {{maxAttempts}})…',
    statusMatchedPendingHuman:
      'La celda coincide con la cotización. Confirme el resultado tras revisar la ventana externa.',
    statusMatchedHumanConfirmed: 'La coincidencia y su confirmación manual se registraron por separado.',
    statusMismatch:
      'El valor o contexto observado no coincide ({{reason}}). No se reintenta ni revierte automáticamente.',
    indeterminateCheckCell: 'Es posible que el valor se haya ingresado. Verifique la celda directamente.',
    confirmResultButton: 'Confirmar resultado',
    confirmedBadge: 'Confirmado por usuario',
    inspectTargetButton: 'Revisar destino',
    startOverButton: 'Empezar de nuevo',
  },
  'zh-CN': {
    title: '写入后单元格独立复核',
    unsavedBadge: '外部表单未保存',
    unsavedNotice: '外部表单仍处于未保存、未提交状态。请在目标应用中直接核对后再保存。',
    noExternalUndoNotice: '外部应用单元格不支持自动回滚，也不会显示 5 秒撤销按钮。',
    sourceLabel: '已核验报价来源',
    sourceValue: '报价 {{quoteRevision}} · {{itemCode}} · {{expectedPrice}}',
    observedLabel: '独立重读观测结果',
    observedEmpty: '{{targetSummary}} · 空白',
    observedValue: '{{targetSummary}} · {{observedDisplay}}',
    observedUnknown: '{{targetSummary}} · 无法确认',
    statusUnchangedNotAttempted: '未执行外部单元格修改，目标保持原状。',
    statusUnchangedStillEmpty: '写入返回成功后独立重读仍观测为空白，不计为任务完成。',
    statusPending: '正在独立重读目标单元格（第 {{attempts}}/{{maxAttempts}} 次）…',
    statusMatchedPendingHuman: '新画面中目标单元格与报价一致，请在核对外部窗口后点击确认结果。',
    statusMatchedHumanConfirmed: '目标一致验证与用户最终确认已作为独立事件分别记录。',
    statusMismatch: '观测值或上下文与批准内容不一致（{{reason}}），不会自动重写或回滚。',
    indeterminateCheckCell: '可能已输入该值，请直接检查对应单元格',
    confirmResultButton: '确认结果',
    confirmedBadge: '用户已确认',
    inspectTargetButton: '检查目标',
    startOverButton: '重新开始',
  },
} satisfies Record<SupportedLanguageCode, Record<PriceWriteVerificationKey, string>>

const codes: readonly SupportedLanguageCode[] = ['en', 'ko', 'ja', 'es', 'zh-CN']

export function ensurePriceWriteVerificationResources(): void {
  for (const code of codes) {
    if (!i18n.hasResourceBundle(code, 'priceWriteVerification')) {
      i18n.addResourceBundle(code, 'priceWriteVerification', priceWriteVerification[code], true, true)
    }
  }
}

ensurePriceWriteVerificationResources()
