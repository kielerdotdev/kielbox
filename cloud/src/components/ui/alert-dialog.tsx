import { AlertDialog as Base } from '@base-ui/react/alert-dialog'
import { useRef, type RefObject } from 'react'
import { Button } from './button'

export function AlertDialog({
  open,
  onOpenChange,
  title,
  description,
  confirmLabel,
  onConfirm,
  pending,
  progressLabel = 'Working…',
  error,
  returnFocus,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description: string
  confirmLabel: string
  onConfirm: () => void
  pending?: boolean
  progressLabel?: string
  error?: string | null
  returnFocus?: RefObject<HTMLElement | null>
}) {
  const cancel = useRef<HTMLButtonElement>(null)
  return (
    <Base.Root open={open} onOpenChange={onOpenChange}>
      <Base.Portal>
        <Base.Backdrop className="fixed inset-0 bg-black/60 transition-opacity data-[ending-style]:opacity-0 data-[starting-style]:opacity-0" />
        <Base.Popup initialFocus={cancel} finalFocus={returnFocus ?? true} className="alert-dialog fixed left-1/2 top-1/2 w-[min(26rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 rounded-card bg-surface-2 p-5 shadow-float transition-all data-[ending-style]:scale-95 data-[starting-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:opacity-0">
          <Base.Title className="text-[15px] font-semibold">{title}</Base.Title>
          <Base.Description className="mt-1 text-[12.5px] text-t2">{description}</Base.Description>
          {pending ? <p className="mt-3 text-t2" role="status">{progressLabel} You can close this dialog while it finishes.</p> : null}
          {error ? <p className="mt-3 text-rec-text" role="alert">{error}</p> : null}
          <div className="mt-5 flex flex-wrap justify-end gap-2">
            <Base.Close render={<Button ref={cancel} variant="ghost" />}>{pending ? 'Close' : 'Cancel'}</Base.Close>
            <Button variant="danger" disabled={pending} onClick={onConfirm}>
              {pending ? progressLabel : confirmLabel}
            </Button>
          </div>
        </Base.Popup>
      </Base.Portal>
    </Base.Root>
  )
}
