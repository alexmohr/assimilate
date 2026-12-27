// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// An OpenID Connect provider for the end-to-end tests: just enough of one to sign in to
// Assimilate from a browser. It has one client and no passwords, and signs in whatever
// username is typed. It checks the client and PKCE the way a real provider does, so a
// server that got either wrong is turned away. Never use it for anything else.

import {
  createHash,
  createPublicKey,
  generateKeyPairSync,
  randomUUID,
  sign,
  timingSafeEqual,
} from 'node:crypto'
import { readFileSync } from 'node:fs'
import { createServer } from 'node:https'

const PORT = 9443
/** How long a sign-in may take, and how long its ID token is valid. */
const LIFETIME_SECS = 300
const MAX_FORM_BYTES = 16 * 1024

function required(name) {
  const value = process.env[name]
  if (!value) throw new Error(`${name} must be set`)
  return value
}

/** What the provider calls itself, and where the server reaches it. */
const ISSUER = required('SSO_ISSUER')
/** Where the browser reaches it, which is outside the server's network. */
const BROWSER_URL = required('SSO_BROWSER_URL')
const CLIENT_ID = required('SSO_CLIENT_ID')
const CLIENT_SECRET = required('SSO_CLIENT_SECRET')
const REDIRECT_URI = required('SSO_REDIRECT_URI')
/** The groups everyone who signs in belongs to. */
const GROUPS = required('SSO_GROUPS').split(',')

const KEY_ID = 'e2e-key'
const { privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 })
const publishedKey = {
  ...createPublicKey(privateKey).export({ format: 'jwk' }),
  kid: KEY_ID,
  use: 'sig',
  alg: 'RS256',
}

/** Sign-ins waiting for a username, by the ID in the form. */
const pending = new Map()
/** Finished sign-ins waiting for the server to trade in their code, by code. */
const codes = new Map()

/** A request that is answered with an error instead of a sign-in. */
class Refused extends Error {
  constructor(status, reason) {
    super(reason)
    this.status = status
  }
}

/** Fails unless every one of `expected` is in `params` with that value. */
function expectParams(params, expected) {
  for (const [name, value] of Object.entries(expected)) {
    if (params.get(name) !== value) throw new Refused(400, `wrong or missing ${name}`)
  }
}

/** Removes and returns the entry `id` of `entries`, so each works once. */
function take(entries, id) {
  const entry = entries.get(id)
  entries.delete(id)
  if (!entry || entry.expires < Date.now()) throw new Refused(400, 'unknown or expired sign-in')
  return entry
}

async function readForm(request) {
  let body = ''
  for await (const chunk of request) {
    body += chunk
    if (body.length > MAX_FORM_BYTES) throw new Refused(413, 'too much data')
  }
  return new URLSearchParams(body)
}

function json(response, body) {
  response.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' })
  response.end(JSON.stringify(body))
}

function discovery(response) {
  json(response, {
    issuer: ISSUER,
    authorization_endpoint: `${BROWSER_URL}/authorize`,
    token_endpoint: `${ISSUER}/token`,
    jwks_uri: `${ISSUER}/keys`,
    response_types_supported: ['code'],
    subject_types_supported: ['public'],
    id_token_signing_alg_values_supported: ['RS256'],
    code_challenge_methods_supported: ['S256'],
    token_endpoint_auth_methods_supported: ['client_secret_basic'],
  })
}

/** Checks the sign-in the server sent the browser here with and asks who it is. */
function authorize(response, params) {
  expectParams(params, {
    response_type: 'code',
    client_id: CLIENT_ID,
    redirect_uri: REDIRECT_URI,
    code_challenge_method: 'S256',
  })
  if (!params.get('scope')?.split(' ').includes('openid')) throw new Refused(400, 'no openid scope')
  const [state, nonce, challenge] = ['state', 'nonce', 'code_challenge'].map((name) => {
    const value = params.get(name)
    if (!value) throw new Refused(400, `missing ${name}`)
    return value
  })
  const id = randomUUID()
  pending.set(id, { state, nonce, challenge, expires: Date.now() + LIFETIME_SECS * 1000 })
  response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' })
  response.end(`<!doctype html>
<html lang="en">
  <title>Test provider</title>
  <h1>Test provider</h1>
  <form method="post" action="/sign-in">
    <input type="hidden" name="id" value="${id}">
    <label>Username <input name="username" required></label>
    <button>Sign in</button>
  </form>
</html>
`)
}

/** Sends the browser back to the server with a code. */
function signIn(response, form) {
  const username = form.get('username')
  if (!username) throw new Refused(400, 'missing username')
  const login = take(pending, form.get('id'))
  const code = randomUUID()
  codes.set(code, { ...login, username })
  const back = new URL(REDIRECT_URI)
  back.searchParams.set('code', code)
  back.searchParams.set('state', login.state)
  response.writeHead(303, { location: back.href })
  response.end()
}

const sha256 = (text) => createHash('sha256').update(text).digest()

/** Whether `header` is the Basic authentication of the one client, each half form-encoded. */
function isClient(header) {
  const [scheme, credentials = ''] = (header ?? '').split(' ')
  const [id, secret = ''] = Buffer.from(credentials, 'base64').toString().split(':')
  const decode = (text) => new URLSearchParams(`v=${text}`).get('v')
  return (
    scheme === 'Basic' &&
    decode(id) === CLIENT_ID &&
    timingSafeEqual(sha256(decode(secret)), sha256(CLIENT_SECRET))
  )
}

function idToken({ username, nonce }) {
  const now = Math.floor(Date.now() / 1000)
  const encode = (value) => Buffer.from(JSON.stringify(value)).toString('base64url')
  const header = { alg: 'RS256', typ: 'JWT', kid: KEY_ID }
  const claims = {
    iss: ISSUER,
    sub: `id-of-${username}`,
    aud: CLIENT_ID,
    iat: now,
    exp: now + LIFETIME_SECS,
    nonce,
    preferred_username: username,
    groups: GROUPS,
  }
  const signed = `${encode(header)}.${encode(claims)}`
  return `${signed}.${sign('sha256', Buffer.from(signed), privateKey).toString('base64url')}`
}

/** Trades a code in for an ID token. */
function token(request, response, form) {
  if (!isClient(request.headers.authorization)) throw new Refused(401, 'wrong client')
  expectParams(form, { grant_type: 'authorization_code', redirect_uri: REDIRECT_URI })
  const login = take(codes, form.get('code'))
  const verifier = form.get('code_verifier') ?? ''
  if (sha256(verifier).toString('base64url') !== login.challenge) {
    throw new Refused(400, 'wrong code_verifier')
  }
  json(response, {
    access_token: randomUUID(),
    token_type: 'Bearer',
    expires_in: LIFETIME_SECS,
    id_token: idToken(login),
  })
}

async function answer(request, response) {
  const url = new URL(request.url, BROWSER_URL)
  switch (`${request.method} ${url.pathname}`) {
    case 'GET /.well-known/openid-configuration':
      return discovery(response)
    case 'GET /keys':
      return json(response, { keys: [publishedKey] })
    case 'GET /authorize':
      return authorize(response, url.searchParams)
    case 'POST /sign-in':
      return signIn(response, await readForm(request))
    case 'POST /token':
      return token(request, response, await readForm(request))
    default:
      throw new Refused(404, 'no such page')
  }
}

const options = {
  cert: readFileSync(required('SSO_CERT_FILE')),
  key: readFileSync(required('SSO_KEY_FILE')),
}
const server = createServer(options, (request, response) => {
  answer(request, response).catch((error) => {
    const refused = error instanceof Refused
    console.error(`${request.method} refused: ${refused ? error.message : error.stack}`)
    response.writeHead(refused ? error.status : 500, { 'content-type': 'text/plain' })
    response.end(refused ? error.message : 'internal error')
  })
})
server.listen(PORT, () => console.log(`Test provider ${ISSUER} listens on port ${PORT}`))
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => process.exit(0))
