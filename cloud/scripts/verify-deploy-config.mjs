import { readFile } from 'node:fs/promises'

const config = JSON.parse(await readFile(new URL('../dist/server/wrangler.json', import.meta.url), 'utf8'))
const vars = config.vars ?? {}
const errors = []
const required = ['APP_HOST', 'SHARE_HOST', 'ACCESS_TEAM_DOMAIN', 'ACCESS_AUD', 'R2_ACCOUNT_ID', 'R2_BUCKET_NAME']

if (vars.ENVIRONMENT !== 'production') errors.push('Select the production environment.')
for (const name of required) {
  const value = vars[name]
  if (typeof value !== 'string' || !value.trim() || /^(replace-with-|https:\/\/example\.cloudflareaccess\.com$)/.test(value)) {
    errors.push(`Set ${name} in wrangler.jsonc.`)
  }
}

for (const name of ['APP_HOST', 'SHARE_HOST']) {
  const host = vars[name]
  if (typeof host !== 'string' || !/^[a-z0-9][a-z0-9.-]*\.[a-z0-9]+$/i.test(host) || /(^|\.)example\.com$/i.test(host)) {
    errors.push(`Use a real hostname for ${name}.`)
  } else if (!config.routes?.some(route => route.custom_domain === true && route.pattern?.toLowerCase() === host.toLowerCase())) {
    errors.push(`Add a custom-domain route for ${name}.`)
  }
}
if (typeof vars.APP_HOST === 'string' && typeof vars.SHARE_HOST === 'string' &&
    vars.APP_HOST.toLowerCase() === vars.SHARE_HOST.toLowerCase()) {
  errors.push('Use different app and share hostnames.')
}
const database = config.d1_databases?.find(binding => binding.binding === 'DB')
if (!database?.database_id || database.database_id === '00000000-0000-0000-0000-000000000000') {
  errors.push('Set the D1 database ID for DB.')
}
if (!config.r2_buckets?.some(binding => binding.binding === 'BUCKET' && binding.bucket_name === vars.R2_BUCKET_NAME)) {
  errors.push('Match the BUCKET binding to R2_BUCKET_NAME.')
}

if (errors.length) {
  console.error(`Cloud deployment config needs attention.\n${errors.map(error => `- ${error}`).join('\n')}`)
  process.exitCode = 1
}
