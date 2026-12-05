import { useTranslation } from 'react-i18next'
import type { CodexApprovalDto } from '../types'
import { AgentApprovalModal } from './AgentApprovalModal'

interface CodexApprovalModalProps {
  approval: CodexApprovalDto
  onDismiss: () => void
}

/**
 * Backwards-compatible Codex `app-server` approval modal wrapper (E21 #5044).
 * Delegates all fail-closed UI and `respond_codex_approval` IPC handling to
 * `AgentApprovalModal` (ADR-036 #14135).
 */
export function CodexApprovalModal({ approval, onDismiss }: CodexApprovalModalProps) {
  const { t } = useTranslation()
  return (
    <AgentApprovalModal
      approval={approval}
      onDismiss={onDismiss}
      defaultTitle={t('codex.approvalTitle', 'Codex Approval')}
    />
  )
}
