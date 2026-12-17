import { useCallback, useEffect, useRef, useState } from 'react'
import { Modal } from '@/components/overlay/Modal'
import { Button } from '@/components/ui/Button'
import { Input } from '@/components/ui/Input'
import { useModal } from '@/app/providers/ModalProvider'
import { useT } from '@/app/providers/LocaleProvider'
import { findProvider } from '@/features/ai/providers'
import { readClipboard } from '@/lib/clipboard'
import type { AiAuthResult, AiDetectResult, AiProvider, AiProviderConfig } from '@/types/ai'

/** Código OAuth que a página da Google mostra (ex.: 4/0AUn6Hd_…). */
const GOOGLE_OAUTH_CODE_RE = /\b(4\/[0-9A-Za-z_-]{20,})\b/

function extractGoogleOauthCode(text: string): string | null {
  const m = text.trim().match(GOOGLE_OAUTH_CODE_RE)
  return m?.[1] ?? null
}

type AiConnectModalProps = {
  provider: AiProvider
  initial: AiProviderConfig
  onDetect: (cliPath: string) => Promise<AiDetectResult | null>
  onTestAuth: (cliPath: string) => Promise<AiAuthResult | null>
  onCliLogin: (cliPath: string, mode?: 'oauth' | 'terminal') => Promise<AiAuthResult | null>
  onCompleteOAuth?: (code: string) => Promise<AiAuthResult | null>
  onSave: (config: AiProviderConfig) => Promise<void>
}

export function AiConnectModal({
  provider,
  initial,
  onDetect,
  onTestAuth,
  onCliLogin,
  onCompleteOAuth,
  onSave,
}: AiConnectModalProps) {
  const t = useT()
  const { closeModal } = useModal()
  const meta = findProvider(provider)
  const [cliPath, setCliPath] = useState(initial.cliPath)
  const [detect, setDetect] = useState<AiDetectResult | null>(null)
  const [authOk, setAuthOk] = useState(provider === 'antigravity' ? false : initial.connected)
  const [oauthCode, setOauthCode] = useState('')
  const [awaitingCode, setAwaitingCode] = useState(false)
  const [statusDetail, setStatusDetail] = useState<string | null>(null)
  const [detecting, setDetecting] = useState(false)
  const [testingAuth, setTestingAuth] = useState(false)
  const [loggingIn, setLoggingIn] = useState(false)
  const [saving, setSaving] = useState(false)
  const submittingCodeRef = useRef(false)
  const lastClipboardCodeRef = useRef<string | null>(null)

  useEffect(() => {
    setCliPath(initial.cliPath)
    setAuthOk(provider === 'antigravity' ? false : initial.connected)
    setDetect(null)
    setOauthCode('')
    setAwaitingCode(false)
    setStatusDetail(null)
    lastClipboardCodeRef.current = null
  }, [initial.cliPath, initial.connected, provider])

  const submitOauthCode = useCallback(
    async (raw: string, source: 'manual' | 'clipboard') => {
      if (!onCompleteOAuth || submittingCodeRef.current) return
      const code = extractGoogleOauthCode(raw) ?? raw.trim()
      if (!code) return
      submittingCodeRef.current = true
      setLoggingIn(true)
      setOauthCode(code)
      setStatusDetail(
        source === 'clipboard'
          ? t('settings.ai.oauth.clipboardDetected')
          : t('settings.ai.oauth.confirming'),
      )
      try {
        const res = await onCompleteOAuth(code)
        if (!res) return
        setStatusDetail(res.detail)
        setAuthOk(res.ok)
        if (res.ok) {
          setAwaitingCode(false)
          setOauthCode('')
        }
      } finally {
        submittingCodeRef.current = false
        setLoggingIn(false)
      }
    },
    [onCompleteOAuth, t],
  )

  // Automático: quando a Google copia o código, o Questlog pega da área de transferência.
  useEffect(() => {
    if (provider !== 'antigravity' || !awaitingCode || authOk || !onCompleteOAuth) return
    let cancelled = false
    const tick = async () => {
      if (cancelled || submittingCodeRef.current) return
      try {
        const text = await readClipboard()
        const code = extractGoogleOauthCode(text || '')
        if (!code || code === lastClipboardCodeRef.current) return
        lastClipboardCodeRef.current = code
        await submitOauthCode(code, 'clipboard')
      } catch {
        // clipboard indisponível — usuário ainda pode colar manualmente
      }
    }
    void tick()
    const id = window.setInterval(() => void tick(), 900)
    return () => {
      cancelled = true
      window.clearInterval(id)
    }
  }, [provider, awaitingCode, authOk, onCompleteOAuth, submitOauthCode])

  if (!meta) return null

  const busy = detecting || testingAuth || loggingIn || saving
  const needsOauthPaste = provider === 'antigravity'

  const handleDetect = async () => {
    setDetecting(true)
    try {
      const res = await onDetect(cliPath)
      setDetect(res)
      if (res?.found && res.path) setCliPath(res.path)
      if (meta.auth === 'terminal' && res?.found) setAuthOk(true)
    } finally {
      setDetecting(false)
    }
  }

  const handleVerify = async () => {
    setTestingAuth(true)
    setStatusDetail(t('settings.ai.oauth.verifying'))
    try {
      const res = await onTestAuth(cliPath)
      if (res) {
        setAuthOk(res.ok)
        setStatusDetail(res.detail)
      }
    } finally {
      setTestingAuth(false)
    }
  }

  const handleConnect = async (mode: 'oauth' | 'terminal' = 'oauth') => {
    setLoggingIn(true)
    try {
      const res = await onCliLogin(cliPath, mode)
      if (!res) return
      setStatusDetail(res.detail)
      if (res.mode === 'oauth-code') {
        setAwaitingCode(true)
        setAuthOk(false)
        // Ignora código antigo já na área de transferência (é de outra sessão OAuth).
        try {
          const existing = await readClipboard()
          lastClipboardCodeRef.current = extractGoogleOauthCode(existing || '')
        } catch {
          lastClipboardCodeRef.current = null
        }
      } else if (res.mode === 'cli-login' && needsOauthPaste) {
        // Terminal já logado no keyring — verifica no app sem pedir código de novo.
        setAwaitingCode(false)
        setLoggingIn(false)
        setTestingAuth(true)
        setStatusDetail(t('settings.ai.oauth.verifying'))
        try {
          const auth = await onTestAuth(cliPath)
          if (auth) {
            setAuthOk(auth.ok)
            setStatusDetail(auth.detail)
          }
        } finally {
          setTestingAuth(false)
        }
        return
      }
    } finally {
      setLoggingIn(false)
    }
  }

  const canSave =
    cliPath.trim().length > 0 &&
    (meta.auth === 'terminal' ? Boolean(detect?.found || authOk) : authOk)

  const handleSave = async () => {
    if (!canSave) return
    setSaving(true)
    try {
      await onSave({
        cliPath: cliPath.trim(),
        model: initial.model.trim() || meta.modelPlaceholder,
        connected: true,
        enabled: true,
      })
      closeModal()
    } finally {
      setSaving(false)
    }
  }

  return (
    <Modal title={t('settings.ai.connect.title', { name: meta.name })} wide>
      <p className="stModalIntro">{t(meta.blurbKey)}</p>

      <div className="stFieldStack">
        <div className="stFieldRow">
          <label className="stFieldRowLabel" htmlFor={`ai-modal-cli-${provider}`}>
            CLI
          </label>
          <div className="stPathRow">
            <Input
              id={`ai-modal-cli-${provider}`}
              value={cliPath}
              onChange={(e) => setCliPath(e.target.value)}
              placeholder={meta.cliPlaceholder}
              autoComplete="off"
              spellCheck={false}
            />
            <div className="stPathActions">
              <Button variant="secondary" size="sm" onClick={() => void handleDetect()} disabled={busy}>
                {detecting ? '…' : t('settings.ai.detect')}
              </Button>
            </div>
          </div>
          {detect ? (
            <p className={`stNote${detect.found ? ' is-ok' : ' is-err'}`} role="status">
              {detect.found
                ? `${detect.path}${detect.version ? ` · ${detect.version}` : ''}`
                : detect.error}
            </p>
          ) : null}
        </div>

        {meta.auth === 'browser' ? (
          <div className="stFieldRow">
            <div className="stPathActions">
              <Button
                variant="secondary"
                size="sm"
                onClick={() => void handleConnect('oauth')}
                disabled={busy}
              >
                {loggingIn && !awaitingCode ? '…' : t('settings.ai.openLogin')}
              </Button>
              {needsOauthPaste ? (
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => void handleConnect('terminal')}
                  disabled={busy}
                >
                  {t('settings.ai.openTerminalLogin')}
                </Button>
              ) : null}
              <Button variant="secondary" size="sm" onClick={() => void handleVerify()} disabled={busy}>
                {testingAuth ? '…' : t('settings.ai.verify')}
              </Button>
            </div>

            {needsOauthPaste ? (
              <div className="stPathRow" style={{ marginTop: 8 }}>
                <Input
                  id={`ai-modal-oauth-${provider}`}
                  value={oauthCode}
                  onChange={(e) => {
                    setOauthCode(e.target.value)
                    if (e.target.value.trim()) setAwaitingCode(true)
                  }}
                  placeholder={t('settings.ai.oauth.codePlaceholder')}
                  autoComplete="off"
                  spellCheck={false}
                />
                <div className="stPathActions">
                  <Button
                    variant="primary"
                    size="sm"
                    onClick={() => void submitOauthCode(oauthCode, 'manual')}
                    disabled={busy || !oauthCode.trim() || !onCompleteOAuth}
                  >
                    {loggingIn && awaitingCode ? '…' : t('settings.ai.oauth.confirm')}
                  </Button>
                </div>
              </div>
            ) : null}

            <p className={`stNote${authOk ? ' is-ok' : ''}`} role="status">
              {authOk
                ? t('settings.ai.auth.ok')
                : statusDetail ||
                  t(
                    awaitingCode
                      ? 'settings.ai.oauth.pasteHint'
                      : (meta.authHelpKey ?? 'settings.ai.auth.hint'),
                  )}
            </p>
          </div>
        ) : (
          <p className="stNote" role="status">
            {t(meta.authHelpKey ?? 'settings.ai.auth.opencode')}
          </p>
        )}

        <p className="stNote">{t('settings.ai.modelHint')}</p>
      </div>

      <div className="modal-actions">
        <Button onClick={closeModal} disabled={saving}>
          {t('common.cancel')}
        </Button>
        <Button variant="primary" onClick={() => void handleSave()} disabled={busy || !canSave}>
          {saving ? t('common.saving') : t('settings.ai.saveConnection')}
        </Button>
      </div>
    </Modal>
  )
}
