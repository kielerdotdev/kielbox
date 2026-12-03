import { useMutation, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { Link } from '@tanstack/react-router'
import { Film, Image as ImageIcon, Star } from 'lucide-react'
import type { ItemJson } from '../functions/types'
import { updateItem } from '../functions/items'
import { formatShortDate, formatDuration, formatSize, KIND_LABEL } from '../lib/format'
import { changeCachedItem, type LibrarySearch } from '../lib/library-query'
import { useToast } from './ui/toast'

export function Card({ item, librarySearch }: { item: ItemJson; librarySearch: LibrarySearch }) {
  const isImage = item.content_type.startsWith('image/')
  const thumb = item.thumb_url
  const [failedThumb, setFailedThumb] = useState<string | null>(null)
  const client = useQueryClient()
  const toast = useToast()
  const favorite = useMutation({
    scope: { id: item.id },
    mutationFn: (desired: boolean) => updateItem({ data: { id: item.id, favorite: desired } }),
    onSuccess: ({ item: saved }) => changeCachedItem(client, saved.id, saved),
    onError: () => toast.add({ title: 'Could not save favorite', description: 'Check your connection and try again.' }),
  })
  const starred = favorite.isPending ? favorite.variables : item.favorite
  return (
    <article className="capture-card">
      <Link to="/items/$itemId" params={{ itemId: item.id }} search={librarySearch} className="capture-link">
        <div className="capture-thumb" aria-hidden>
          {thumb && failedThumb !== thumb ? <img src={thumb} alt="" loading="lazy" decoding="async" onError={() => setFailedThumb(thumb)} /> : <div className="thumb-fallback">{isImage ? <ImageIcon size={26} aria-hidden /> : <Film size={26} aria-hidden />}<span>{item.content_type.split('/')[1]?.toUpperCase()}</span></div>}
          <span className="thumb-label">{KIND_LABEL[item.kind]}</span>
          <span className="thumb-label thumb-detail">{item.duration_ms != null ? formatDuration(item.duration_ms) : formatSize(item.size)}</span>
        </div>
        <div className="capture-caption"><span title={item.title}>{item.title}</span><time dateTime={new Date(item.captured_at).toISOString()} className="capture-date">{formatShortDate(item.captured_at)}</time></div>
      </Link>
      <button type="button" className="favorite-button" aria-label={`Favorite ${item.title}`} aria-pressed={starred} disabled={favorite.isPending} onClick={() => favorite.mutate(!item.favorite)}><Star size={16} fill={starred ? 'currentColor' : 'none'} aria-hidden /></button>
    </article>
  )
}
