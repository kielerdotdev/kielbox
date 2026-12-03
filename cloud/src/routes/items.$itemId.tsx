import { useMutation, useQueryClient } from '@tanstack/react-query'
import { createFileRoute, Link, notFound, useBlocker, useNavigate } from '@tanstack/react-router'
import { ArrowLeft, Download, Star, Trash2 } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Player } from '../components/Player'
import { SharePanel } from '../components/SharePanel'
import { AlertDialog } from '../components/ui/alert-dialog'
import { Button } from '../components/ui/button'
import { Input } from '../components/ui/field'
import { Skeleton } from '../components/ui/skeleton'
import { Tooltip } from '../components/ui/tooltip'
import { useToast } from '../components/ui/toast'
import { deleteItem, getItem, updateItem } from '../functions/items'
import { formatStamp, formatDuration, formatSize, KIND_LABEL } from '../lib/format'
import { changeCachedItem } from '../lib/library-query'
import { clearShareDraft } from '../lib/share-draft'
import { captureTitleSchema, itemIdSchema, librarySearchSchema, MAX_TITLE_LENGTH } from '../lib/contracts'

export const Route = createFileRoute('/items/$itemId')({
  validateSearch: librarySearchSchema,
  loader: async ({ params, abortController }) => {
    if (!itemIdSchema.safeParse({ id: params.itemId }).success) throw notFound()
    const detail = await getItem({ data: { id: params.itemId }, signal: abortController.signal })
    if (!detail) throw notFound()
    return detail
  },
  pendingComponent: () => <div className="detail-page" aria-busy><h1>Loading capture…</h1><Skeleton className="capture-player" /></div>,
  component: DetailRoute,
})

function DetailRoute() {
  const data = Route.useLoaderData()
  return <Detail key={data.item.id} data={data} />
}

function Detail({ data }: { data: NonNullable<Awaited<ReturnType<typeof getItem>>> }) {
  const itemId = data.item.id
  const search = Route.useSearch()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const toast = useToast()
  const [savedItem, setSavedItem] = useState(data.item)
  const [renaming, setRenaming] = useState(false)
  const [title, setTitle] = useState(data.item.title)
  const [renameError, setRenameError] = useState<string | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const renameButton = useRef<HTMLButtonElement>(null)
  const deleteButton = useRef<HTMLButtonElement>(null)
  const backButton = useRef<HTMLAnchorElement>(null)
  const returnToRename = useRef(false)
  const saving = useRef(false)
  const deleting = useRef(false)
  const dirty = renaming && title !== savedItem.title
  const blocker = useBlocker({ shouldBlockFn: () => dirty, enableBeforeUnload: dirty, withResolver: true })
  useEffect(() => setSavedItem(data.item), [data.item])

  useEffect(() => {
    if (!renaming && returnToRename.current) {
      renameButton.current?.focus()
      returnToRename.current = false
    }
  }, [renaming])

  const finishRename = () => {
    returnToRename.current = true
    setRenaming(false)
    setRenameError(null)
  }
  const update = useMutation({
    scope: { id: itemId },
    mutationFn: (patch: { title?: string; favorite?: boolean }) => updateItem({ data: { id: itemId, ...patch } }),
    onError: (_error, patch) => {
      if (patch.title !== undefined) setRenameError('Couldn’t save the title. Your changes are still here. Try again.')
      else toast.add({ title: 'Could not save favorite', description: 'Check your connection and try again.' })
    },
    onSuccess: async ({ item }, patch) => {
      setSavedItem(item)
      if (patch.title !== undefined) finishRename()
      toast.add({ title: patch.title !== undefined ? 'Title saved' : 'Favorite updated' })
      await changeCachedItem(queryClient, itemId, item)
    },
    onSettled: () => { saving.current = false },
  })
  const remove = useMutation({
    scope: { id: itemId },
    mutationFn: () => deleteItem({ data: { id: itemId } }),
    onSuccess: async () => {
      clearShareDraft(queryClient, itemId)
      toast.add({ title: 'Capture deleted' })
      await changeCachedItem(queryClient, itemId)
      await navigate({ to: '/', search, replace: true, ignoreBlocker: true })
    },
    onError: () => toast.add({ title: 'Could not delete capture', description: 'Check your connection and try again.' }),
    onSettled: () => { deleting.current = false },
  })
  const busy = update.isPending || remove.isPending
  const favorite = update.isPending ? update.variables.favorite ?? savedItem.favorite : savedItem.favorite
  const save = (patch: { title?: string; favorite?: boolean }) => {
    if (saving.current || deleting.current) return
    saving.current = true
    update.mutate(patch)
  }

  return (
    <div className="detail-page">
      <div className="detail-toolbar">
        <Link ref={backButton} to="/" search={search} className="back-button" aria-label="Back to library"><ArrowLeft size={18} aria-hidden /></Link>
        {renaming ? (
          <form className="rename-form" onKeyDown={(event) => {
            if (event.key === 'Escape' && !update.isPending) finishRename()
          }} onSubmit={(event) => {
            event.preventDefault()
            const parsed = captureTitleSchema.safeParse(title)
            if (!parsed.success) {
              setRenameError('Enter a title with no control characters, up to 300 characters.')
              return
            }
            setRenameError(null)
            if (parsed.data === savedItem.title) finishRename()
            else save({ title: parsed.data })
          }}>
            <Input aria-label="Capture title" aria-invalid={Boolean(renameError)} aria-describedby={renameError ? 'rename-error' : 'rename-hint'}
              value={title} maxLength={MAX_TITLE_LENGTH} readOnly={update.isPending && update.variables.title !== undefined}
              onChange={(event) => { setTitle(event.target.value); setRenameError(null) }} autoFocus />
            <Button variant="primary" type="submit" disabled={busy}>{update.isPending && update.variables.title !== undefined ? 'Saving…' : 'Save'}</Button>
            <Button variant="ghost" onClick={finishRename} disabled={update.isPending}>Cancel</Button>
            {renameError ? <p id="rename-error" role="alert" className="rename-error">{renameError}</p>
              : <span id="rename-hint" className="rename-hint">Enter saves · Esc cancels</span>}
          </form>
        ) : (
          <div className="detail-title"><h1>{savedItem.title}</h1><Button ref={renameButton} variant="ghost" disabled={busy} onClick={() => { setTitle(savedItem.title); setRenaming(true) }}>Rename</Button></div>
        )}
        <div className="detail-actions">
          <Tooltip label={favorite ? 'Unfavorite' : 'Favorite'}>
            <Button variant="ghost" aria-label="Favorite capture" aria-pressed={favorite} disabled={busy} onClick={() => save({ favorite: !savedItem.favorite })}><Star size={16} fill={favorite ? 'currentColor' : 'none'} aria-hidden /></Button>
          </Tooltip>
          <a href={`${savedItem.media_url}?download=1`} className="download-button"><Download size={16} aria-hidden /> Download</a>
          <Button ref={deleteButton} variant="danger" disabled={busy} onClick={() => { remove.reset(); setConfirmDelete(true) }}><Trash2 size={16} aria-hidden /> Delete</Button>
        </div>
      </div>
      <div className="detail-columns">
        <div className="detail-media">
          <Player item={savedItem} />
          <dl className="capture-metadata">
            <div><dt>Kind</dt><dd>{KIND_LABEL[savedItem.kind]}</dd></div>
            <div><dt>Captured</dt><dd>{formatStamp(savedItem.captured_at)}</dd></div>
            {savedItem.width && savedItem.height ? <div><dt>Dimensions</dt><dd className="font-mono">{savedItem.width} × {savedItem.height}</dd></div> : null}
            {savedItem.duration_ms != null ? <div><dt>Duration</dt><dd className="font-mono">{formatDuration(savedItem.duration_ms)}</dd></div> : null}
            <div><dt>Size</dt><dd className="font-mono">{formatSize(savedItem.size)}</dd></div>
          </dl>
        </div>
        <SharePanel itemId={itemId} initialPage={data.sharePage} />
      </div>
      <AlertDialog open={confirmDelete} onOpenChange={setConfirmDelete} title="Delete this capture?"
        description={`“${savedItem.title}” will be removed from your library. Any share links will stop working. This can’t be undone.`}
        confirmLabel="Delete capture" progressLabel="Deleting…" pending={remove.isPending} returnFocus={remove.isPending ? backButton : deleteButton}
        error={remove.isError ? 'The capture could not be deleted. Try again.' : null} onConfirm={() => {
          if (deleting.current || saving.current) return
          deleting.current = true
          remove.mutate()
        }} />
      <AlertDialog open={blocker.status === 'blocked'} onOpenChange={(open) => { if (!open) blocker.reset?.() }}
        title="Discard the title change?" description="Your title has unsaved changes. Stay here to save them."
        confirmLabel="Discard changes" onConfirm={() => blocker.proceed?.()} />
    </div>
  )
}
