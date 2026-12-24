import type { SupportedLanguageCode } from './index'

const en = {
  optIn: 'Select both files for price guidance',
  scope:
    'For guidance, allow Maekon to reopen the two saved files on this device for up to 5 minutes after review. Unsaved Excel changes are excluded. Clear the review at any time to stop.',
  choose: 'Use this unit price',
  chooseItem: 'Use this unit price for {{item}}',
  checking: 'Rechecking both saved files…',
  verified: 'Verified unit price',
  saved: 'Only the saved copies were checked. Unsaved Excel changes are excluded.',
  checkAgain: 'Recheck saved files',
  expired: 'The time allowed for rechecking has ended. Select both files again.',
  ended: 'Guidance ended. The unit price selection has been cleared.',
  blocked:
    'Guidance is unavailable in this window or under the current privacy settings. Your selection has been cleared.',
  changed: 'A saved file changed. Guidance has stopped. Select both files again.',
  unavailable: 'The saved files could not be verified. Check for changes and select both files again.',
}

/** These strings are outside locales/*.json, so this type checks that a key exists. */
export type QuoteSourceKey = keyof typeof en

export const quoteSource = {
  en,
  ko: {
    optIn: '단가 안내용으로 두 파일 선택',
    scope:
      '단가 안내를 선택하면 검토 후 최대 5분 동안 이 기기에서 두 저장본을 다시 읽을 수 있습니다. Excel에서 저장하지 않은 변경 사항은 제외됩니다. 결과를 지우면 다시 읽기가 중단됩니다.',
    choose: '이 단가로 안내',
    chooseItem: '{{item}} 품목의 이 단가로 안내',
    checking: '두 저장본을 다시 확인하고 있습니다.',
    verified: '확인한 공급단가',
    saved: '저장본만 확인했습니다. Excel에서 저장하지 않은 변경 사항은 제외됩니다.',
    checkAgain: '저장본 다시 확인',
    expired: '원본을 다시 확인할 수 있는 시간이 지났습니다. 두 파일을 다시 선택하세요.',
    ended: '안내를 종료하고 단가 선택을 해제했습니다.',
    blocked: '현재 창이나 개인정보 보호 설정에서는 안내를 사용할 수 없어 단가 선택을 지웠습니다.',
    changed: '저장본이 변경되어 안내를 중단했습니다. 두 파일을 다시 선택하세요.',
    unavailable: '저장본을 확인할 수 없습니다. 파일의 변경 사항을 확인하고 두 파일을 다시 선택하세요.',
  },
  ja: {
    optIn: '単価の案内用に両方のファイルを選択',
    scope:
      '案内を選ぶと、確認後最大5分間、この端末で保存済みの2つのファイルを再度読み取ります。Excelの未保存の変更は含まれません。結果を消去すると再読み取りを停止します。',
    choose: 'この単価で案内',
    chooseItem: '{{item}} のこの単価で案内',
    checking: '保存済みの両方のファイルを再確認しています。',
    verified: '確認済みの単価',
    saved: '保存済みの内容のみ確認しました。Excelの未保存の変更は含まれません。',
    checkAgain: '保存済みのファイルを再確認',
    expired: '再確認の有効時間が終了しました。両方のファイルを選択し直してください。',
    ended: '案内を終了し、単価の選択を解除しました。',
    blocked: '現在のウィンドウまたはプライバシー設定では案内できないため、単価の選択を解除しました。',
    changed: '保存済みのファイルが変更されたため案内を停止しました。両方のファイルを選択し直してください。',
    unavailable: '保存済みの内容を確認できません。変更の有無を確認し、両方のファイルを選択し直してください。',
  },
  es: {
    optIn: 'Seleccionar los dos archivos para la guía de precios',
    scope:
      'La guía permite volver a leer los dos archivos guardados en este dispositivo durante un máximo de 5 minutos tras la revisión. No incluye cambios sin guardar de Excel. Borra la revisión para detener la lectura.',
    choose: 'Usar este precio unitario',
    chooseItem: 'Usar este precio unitario para {{item}}',
    checking: 'Verificando de nuevo los dos archivos guardados…',
    verified: 'Precio unitario verificado',
    saved: 'Solo se comprobaron las copias guardadas. Se excluyen los cambios sin guardar de Excel.',
    checkAgain: 'Volver a verificar los archivos guardados',
    expired: 'Terminó el plazo de verificación. Vuelve a seleccionar ambos archivos.',
    ended: 'La guía terminó y se borró la selección del precio unitario.',
    blocked: 'La ventana o la configuración de privacidad actual impide usar la guía. Se ha borrado la selección.',
    changed: 'Se modificó un archivo guardado. Se detuvo la guía. Vuelve a seleccionar ambos archivos.',
    unavailable:
      'No se han podido verificar los archivos guardados. Revisa los cambios y vuelve a seleccionar ambos archivos.',
  },
  'zh-CN': {
    optIn: '选择两个文件以获取单价指引',
    scope:
      '选择指引后，Maekon 可在审核后的 5 分钟内在此设备上重新读取两个已保存的文件。未保存的 Excel 更改不在核对范围内。清除审核结果即可停止读取。',
    choose: '使用此单价指引',
    chooseItem: '使用此单价指引 {{item}}',
    checking: '正在重新核对两个已保存的文件…',
    verified: '已核对的单价',
    saved: '只核对了已保存的文件，不包括未保存的 Excel 更改。',
    checkAgain: '重新核对已保存的文件',
    expired: '重新核对时间已结束。请重新选择两个文件。',
    ended: '指引已结束。已清除所选的单价。',
    blocked: '当前窗口或隐私设置不允许使用指引，已清除单价选择。',
    changed: '已保存的文件有更改，指引已停止。请重新选择两个文件。',
    unavailable: '无法核对已保存的文件。请检查更改并重新选择两个文件。',
  },
} satisfies Record<SupportedLanguageCode, Record<QuoteSourceKey, string>>
