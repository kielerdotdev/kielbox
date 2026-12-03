import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Copy } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { createShare, revokeShare, shareHistory } from '../functions/shares'
import type { ShareJson } from '../functions/types'
import { formatStamp, formatLinkStamp } from '../lib/format'
import { reportAccessError } from '../lib/access-session'
import { SHARE_REQUEST_CANNOT_BE_REUSED } from '../lib/contracts'
import { clearShareDraft, createShareDraft, shareDraftQuery, type FreshShareLink, type ShareDraft } from '../lib/share-draft'
import { AlertDialog } from './ui/alert-dialog'
import { Button } from './ui/button'
import { Input } from './ui/field'
import { ToggleGroup } from './ui/toggle-group'
import { Switch } from './ui/switch'
import { useToast } from './ui/toast'

type Expiry = '1d' | '7d' | '30d' | 'never'
const EXPIRY_SECONDS: Record<Expiry, number | null> = { '1d': 86_400, '7d': 7 * 86_400, '30d': 30 * 86_400, never: null }
type Page = Awaited<ReturnType<typeof shareHistory>>

function status(share: ShareJson, now: number): { label: string; live: boolean } {
  if (share.revoked_at !== null) return { label: 'Revoked', live: false }
  if (share.expires_at !== null && share.expires_at <= now) return { label: 'Expired', live: false }
  return { label: 'Active', live: true }
}

function useShareClock(page: Page, fresh: FreshShareLink | null) {
  const [now, setNow] = useState(page.server_now)
  const reference = useRef<{ serverTime: number; localTime: number } | null>(null)
  useEffect(() => {
    if (reference.current?.serverTime !== page.server_now) {
      reference.current = { serverTime: page.server_now, localTime: performance.now() }
    }
    const sample = reference.current
    const expiries = [...page.shares, ...(fresh ? [fresh.share] : [])]
      .flatMap((share) => share.expires_at === null || share.revoked_at !== null ? [] : [share.expires_at])
    let timer: ReturnType<typeof setTimeout>
    const refresh = () => {
      clearTimeout(timer)
      const current = sample.serverTime + performance.now() - sample.localTime
      setNow(current)
      const remaining = Math.min(...expiries.filter((expiry) => expiry > current)) - current
      if (Number.isFinite(remaining)) timer = setTimeout(refresh, Math.min(remaining + 25, 2_147_483_647))
    }
    refresh()
    document.addEventListener('visibilitychange', refresh)
    return () => {
      clearTimeout(timer)
      document.removeEventListener('visibilitychange', refresh)
    }
  }, [page, fresh])
  return now
}

export function SharePanel({ itemId, initialPage }: { itemId: string; initialPage: Page }) {
  const queryClient = useQueryClient()
  const toast = useToast()
  const [expiry, setExpiry] = useState<Expiry>('7d')
  const [allowDownload, setAllowDownload] = useState(true)
  const [revoking, setRevoking] = useState<ShareJson | null>(null)
  const [history, setHistory] = useState<string[]>([])
  const revocation = useRef(false)
  const panelTitle = useRef<HTMLHeadingElement>(null)
  const newLink = useRef<HTMLInputElement>(null)
  const historyTitle = useRef<HTMLHeadingElement>(null)
  const revokeReturn = useRef<HTMLButtonElement>(null)
  const historyKey = ['shares', itemId] as const
  const { data: draft } = useQuery<ShareDraft | null>(shareDraftQuery(itemId))
  const fresh = draft?.status === 'ready' ? draft.link : null
  const cursor = history.at(-1)
  const pageQuery = useQuery({
    queryKey: [...historyKey, cursor ?? ''],
    queryFn: ({ signal }) => shareHistory({ data: { id: itemId, cursor }, signal }),
    initialData: cursor === undefined ? initialPage : undefined,
    initialDataUpdatedAt: initialPage.server_now,
  })
  const page = pageQuery.data ?? initialPage
  const now = useShareClock(page, fresh)
  const freshRevoked = fresh ? page.shares.some((share) => share.id === fresh.share.id && share.revoked_at !== null) : false
  const freshActive = fresh && !freshRevoked && status(fresh.share, now).live
  useEffect(() => {
    if (fresh) {
      setHistory([])
      if (document.activeElement === panelTitle.current) newLink.current?.focus()
    }
  }, [fresh])
  useEffect(() => {
    if (fresh && !freshActive) clearShareDraft(queryClient, itemId, fresh.share.id)
  }, [fresh, freshActive, queryClient, itemId])
  const revoke = useMutation({
    mutationFn: (id: string) => revokeShare({ data: { id } }),
    onSuccess: (_result, id) => {
      clearShareDraft(queryClient, itemId, id)
      setRevoking(null)
      historyTitle.current?.focus()
      toast.add({ title: 'Link revoked' })
      void queryClient.invalidateQueries({ queryKey: historyKey })
    },
    onError: () => toast.add({ title: 'Could not revoke the link', description: 'Check your connection and try again.' }),
    onSettled: () => { revocation.current = false },
  })

  const submitCreate = () => {
    panelTitle.current?.focus({ preventScroll: true })
    void createShareDraft(queryClient, itemId, { expiry: EXPIRY_SECONDS[expiry], allowDownload }, (request) => createShare({
      data: { id: itemId, expires_in_seconds: request.expiry, allow_download: request.allowDownload, request_token: request.token },
    })).then((created) => {
      if (created) return queryClient.invalidateQueries({ queryKey: historyKey })
    }).catch((error: unknown) => {
      reportAccessError(error)
      if (error instanceof Error && error.message === SHARE_REQUEST_CANNOT_BE_REUSED) {
        toast.add({ title: 'This link can no longer be recovered', description: 'Check the link history before creating another.' })
      }
    })
  }
  const dismiss = (shareId?: string) => {
    panelTitle.current?.focus({ preventScroll: true })
    clearShareDraft(queryClient, itemId, shareId)
  }
  const copy = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url)
      toast.add({ title: 'Link copied' })
    } catch {
      newLink.current?.focus()
      newLink.current?.select()
      toast.add({ title: 'Copy failed', description: 'Copy the selected link manually.' })
    }
  }
  return (
    <aside className="share-panel" aria-labelledby="shares-h">
      <h2 id="shares-h" ref={panelTitle} tabIndex={-1}>Share links</h2>
      {fresh && freshActive ? (
        <div className="fresh-link">
          <h3>Link created</h3>
          <Input ref={newLink} readOnly value={fresh.url} aria-label="New share link" onFocus={(event) => event.currentTarget.select()} />
          <p>Copy it before selecting Done. You can return to this capture in the same tab for up to 10 minutes.</p>
          <div className="flex flex-wrap gap-2">
            <Button variant="primary" onClick={() => void copy(fresh.url)}><Copy size={14} aria-hidden /> Copy link</Button>
            <Button variant="ghost" onClick={() => dismiss(fresh.share.id)}>Done</Button>
          </div>
        </div>
      ) : draft?.status === 'pending' || draft?.status === 'retry' ? (
        <div className="share-create">
          {draft.status === 'pending' ? <p role="status">Creating link…</p> : (
            <>
              <p className="text-rec-text" role="alert">Couldn’t confirm the link was created. Retry to recover the same link.</p>
              <p className="text-t2">The first attempt may have completed. Check Link history before creating a different link.</p>
              <div className="flex flex-wrap gap-2">
                <Button variant="primary" onClick={submitCreate}>Retry link creation</Button>
                <Button variant="ghost" onClick={() => dismiss()}>Close recovery</Button>
              </div>
            </>
          )}
        </div>
      ) : (
        <div className="share-create">
          <div><span className="field-label">Expires after</span><div className="expiry-options">
            <ToggleGroup<Expiry> label="Expires after" value={expiry} onValueChange={setExpiry} choices={[{ value: '1d', label: '1 day' }, { value: '7d', label: '7 days' }, { value: '30d', label: '30 days' }, { value: 'never', label: 'Never' }]} />
          </div></div>
          <Switch checked={allowDownload} onCheckedChange={setAllowDownload} label={<span className="download-label">Show download button<span>Anyone with the link can still view and save the capture.</span></span>} />
          <Button variant="primary" onClick={submitCreate}>Create link</Button>
        </div>
      )}
      <div className="share-list">
        <h3 ref={historyTitle} tabIndex={-1} className="field-label">Link history</h3>
        {pageQuery.isPending ? <p role="status">Loading links…</p> : null}
        {pageQuery.isError ? <div role="alert"><p>Couldn’t load links.</p><Button onClick={() => void pageQuery.refetch()}>Try again</Button></div> : null}
        {pageQuery.data && (page.shares.length ? (
          <ul>
            {page.shares.map((share) => {
              const state = status(share, now)
              return <li key={share.id}>
                <div className="min-w-0">
                  <div className="share-row-title"><span>Created {formatLinkStamp(share.created_at)}</span><span className={`share-status status-${state.label.toLowerCase()}`}><i aria-hidden />{state.label}</span></div>
                  <p>{share.revoked_at !== null ? `Revoked ${formatLinkStamp(share.revoked_at)}` : share.expires_at === null ? 'Never expires' : `${state.live ? 'Expires' : 'Expired'} ${formatLinkStamp(share.expires_at)}`} · {share.view_count} {share.view_count === 1 ? 'view' : 'views'} · Download button {share.allow_download ? 'shown' : 'hidden'}</p>
                </div>
                {state.live ? <Button variant="ghost" disabled={revoke.isPending} onClick={(event) => { revokeReturn.current = event.currentTarget; revoke.reset(); setRevoking(share) }} aria-label={`Revoke link created ${formatLinkStamp(share.created_at)}`}>Revoke</Button> : null}
              </li>
            })}
          </ul>
        ) : <div className="shares-empty"><p>Anyone with a link can view this capture without an account. Links you create are listed here.</p></div>)}
        {cursor || pageQuery.data?.next_cursor ? <nav className="share-history-controls" aria-label="Share history pages">
          {cursor ? <Button disabled={pageQuery.isFetching} onClick={() => setHistory((pages) => pages.slice(0, -1))}>Newer links</Button> : null}
          {pageQuery.data?.next_cursor ? <Button disabled={pageQuery.isFetching} onClick={() => {
            const next = pageQuery.data?.next_cursor
            if (next) setHistory((pages) => [...pages, next])
          }}>Older links</Button> : null}
        </nav> : null}
      </div>
      <AlertDialog open={revoking !== null} onOpenChange={(open) => { if (!open) setRevoking(null) }} title="Revoke this link?"
        description={`The link${revoking ? ` created ${formatStamp(revoking.created_at)}` : ''} will stop working. This can’t be undone.`}
        confirmLabel="Revoke link" progressLabel="Revoking…" pending={revoke.isPending} returnFocus={revoke.isPending ? historyTitle : revokeReturn}
        error={revoke.isError ? 'The link could not be revoked. Try again.' : null} onConfirm={() => {
          if (!revoking || revocation.current) return
          revocation.current = true
          revoke.mutate(revoking.id)
        }} />
    </aside>
  )
}
