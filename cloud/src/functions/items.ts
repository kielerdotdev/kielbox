import { authedGet, authedPost } from './auth'
import { HttpError } from '../server/errors'
import { itemIdSchema, listItemsSchema, updateItemSchema } from '../lib/contracts'
import * as items from '../server/services/items'

export const listItems = authedGet
  .validator(listItemsSchema)
  .handler(({ context, data }) => items.listItems(context.services, data))

export const getItem = authedGet
  .validator(itemIdSchema)
  .handler(async ({ context, data }) => {
    try {
      return await items.getItemDetail(context.services, data.id)
    } catch (error) {
      if (error instanceof HttpError && error.status === 404) return null
      throw error
    }
  })

export const updateItem = authedPost
  .validator(updateItemSchema)
  .handler(({ context, data }) => {
    const { id, ...patch } = data
    return items.patchItem(context.services, id, patch)
  })

export const deleteItem = authedPost
  .validator(itemIdSchema)
  .handler(async ({ context, data }) => {
    await items.deleteItem(context.services, data.id)
    return { ok: true as const }
  })
