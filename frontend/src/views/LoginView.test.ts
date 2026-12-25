// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it, vi, beforeEach } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import LoginView from './LoginView.vue'
import { useAuthStore } from '../stores/auth'
import { useRoute, useRouter } from 'vue-router'
import { getSsoLoginOptions, startSsoLogin } from '../api/sso'

vi.mock('../api/sso', () => ({ getSsoLoginOptions: vi.fn(), startSsoLogin: vi.fn() }))

vi.mock('vue-router', async (importOriginal) => {
  const actual: Record<string, unknown> = await importOriginal()
  return {
    ...actual,
    useRouter: vi.fn(() => ({ push: vi.fn() })),
    useRoute: vi.fn(() => ({ query: {} })),
  }
})

describe('LoginView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(getSsoLoginOptions).mockResolvedValue({ button_label: null, required: false })
  })

  it('renders username and password inputs and submit button', () => {
    const wrapper = renderWithPlugins(LoginView)
    expect(wrapper.find('#username').exists()).toBe(true)
    expect(wrapper.find('#password').exists()).toBe(true)
    expect(wrapper.find('button[type="submit"]').exists()).toBe(true)
  })

  it('allows typing into username and password fields', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const usernameInput = wrapper.find<HTMLInputElement>('#username')
    const passwordInput = wrapper.find<HTMLInputElement>('#password')

    await usernameInput.setValue('testuser')
    await passwordInput.setValue('secret123')

    expect(usernameInput.element.value).toBe('testuser')
    expect(passwordInput.element.value).toBe('secret123')
  })

  it('calls authStore.login on form submit', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    await wrapper.find('#username').setValue('admin')
    await wrapper.find('#password').setValue('password123')
    await wrapper.find('form').trigger('submit.prevent')

    expect(authStore.login).toHaveBeenCalledWith('admin', 'password123', false)
  })

  it('passes rememberMe true when checkbox is checked', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    await wrapper.find('#username').setValue('admin')
    await wrapper.find('#password').setValue('password123')
    await wrapper.find('#remember-me').setValue(true)
    await wrapper.find('form').trigger('submit.prevent')

    expect(authStore.login).toHaveBeenCalledWith('admin', 'password123', true)
  })

  it('shows an error message when login fails', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()
    vi.mocked(authStore.login).mockRejectedValueOnce(new Error('Invalid credentials'))

    await wrapper.find('#username').setValue('admin')
    await wrapper.find('#password').setValue('wrongpass')
    await wrapper.find('form').trigger('submit.prevent')

    await wrapper.vm.$nextTick()
    await wrapper.vm.$nextTick()

    const errorEl = wrapper.find('.form-error')
    expect(errorEl.exists()).toBe(true)
    expect(errorEl.text()).toContain('Invalid credentials')
  })

  it('shows TOTP form when totpRequired is true', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    authStore.totpRequired = true
    authStore.tempToken = 'temp-token-123'

    await wrapper.vm.$nextTick()

    // Should show TOTP verification form instead of login form
    expect(wrapper.find('#totp-code').exists()).toBe(true)
    expect(wrapper.find('button').text()).toContain('Verify')
  })

  it('calls verifyTotp when submitting TOTP code', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    // Set initial state as if login step 1 completed
    authStore.totpRequired = true
    authStore.tempToken = 'temp-token-123'

    await wrapper.vm.$nextTick()

    const totpInput = wrapper.find('#totp-code')
    await totpInput.setValue('123456')
    await wrapper.find('form').trigger('submit.prevent')

    expect(authStore.verifyTotp).toHaveBeenCalledWith('123456', false)
  })

  it('toggles to recovery-code input and submits with the recovery flag set', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    authStore.totpRequired = true
    authStore.tempToken = 'temp-token-123'

    await wrapper.vm.$nextTick()

    const toggleButton = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Use a recovery code instead'))
    expect(toggleButton).toBeDefined()
    await toggleButton!.trigger('click')

    expect(wrapper.find('#totp-code').exists()).toBe(false)
    const recoveryInput = wrapper.find('#totp-recovery-code')
    expect(recoveryInput.exists()).toBe(true)

    await recoveryInput.setValue('aaaaaaaa-bbbbbbbb')
    await wrapper.find('form').trigger('submit.prevent')

    expect(authStore.verifyTotp).toHaveBeenCalledWith('aaaaaaaa-bbbbbbbb', true)
  })

  it('toggling back to the authenticator app clears the recovery code and shows the code input', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    authStore.totpRequired = true
    authStore.tempToken = 'temp-token-123'

    await wrapper.vm.$nextTick()

    const useRecoveryButton = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Use a recovery code instead'))
    await useRecoveryButton!.trigger('click')
    await wrapper.find('#totp-recovery-code').setValue('aaaaaaaa-bbbbbbbb')

    const useAppButton = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Use authenticator app instead'))
    expect(useAppButton).toBeDefined()
    await useAppButton!.trigger('click')

    expect(wrapper.find('#totp-recovery-code').exists()).toBe(false)
    const totpInput = wrapper.find<HTMLInputElement>('#totp-code')
    expect(totpInput.exists()).toBe(true)
    expect(totpInput.element.value).toBe('')
  })

  it('handleBackToLogin resets TOTP state and clears code', async () => {
    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    authStore.totpRequired = true
    authStore.tempToken = 'temp-token-123'

    await wrapper.vm.$nextTick()

    const backButton = wrapper.findAll('button').filter((b) => b.text().includes('Back'))
    expect(backButton.length).toBeGreaterThanOrEqual(1)
    await backButton[0].trigger('click')

    expect(authStore.resetTotpState).toHaveBeenCalled()
  })

  it('redirects to change-password when must_change_password is true', async () => {
    const routerPush = vi.fn()
    vi.mocked(useRouter).mockImplementationOnce(
      () => ({ push: routerPush }) as unknown as ReturnType<typeof useRouter>,
    )

    renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    authStore.user = {
      id: 1,
      username: 'admin',
      role: 'admin',
      must_change_password: true,
      created_at: '2026-01-01T00:00:00Z',
      last_login_at: null,
    }

    await flushPromises()

    expect(routerPush).toHaveBeenCalledWith({
      path: '/change-password',
      query: { next: '/' },
    })
  })

  it('redirects to next path when a normal user logs in without password change', async () => {
    const routerPush = vi.fn()
    vi.mocked(useRouter).mockImplementationOnce(
      () => ({ push: routerPush }) as unknown as ReturnType<typeof useRouter>,
    )

    const wrapper = renderWithPlugins(LoginView)
    const authStore = useAuthStore()

    authStore.user = {
      id: 1,
      username: 'admin',
      role: 'admin',
      must_change_password: false,
      created_at: '2026-01-01T00:00:00Z',
      last_login_at: null,
    }

    await wrapper.vm.$nextTick()
    await wrapper.vm.$nextTick()

    expect(routerPush).toHaveBeenCalledWith('/')
  })

  describe('single sign-on', () => {
    function openedWith(query: Record<string, string>): void {
      vi.mocked(useRoute).mockImplementationOnce(
        () => ({ query }) as unknown as ReturnType<typeof useRoute>,
      )
    }

    it('offers no button while it is off or unknown', async () => {
      const off = renderWithPlugins(LoginView)
      await flushPromises()
      expect(off.find('.login-sso').exists()).toBe(false)

      vi.mocked(getSsoLoginOptions).mockRejectedValueOnce(new Error('down'))
      const unknown = renderWithPlugins(LoginView)
      await flushPromises()
      expect(unknown.find('.login-sso').exists()).toBe(false)
      expect(unknown.find('#password').exists()).toBe(true)
    })

    it('goes to the provider and names the page to come back to', async () => {
      const assign = vi.fn()
      vi.stubGlobal('location', { assign })
      vi.mocked(getSsoLoginOptions).mockResolvedValue({ button_label: 'Company', required: true })
      vi.mocked(startSsoLogin).mockResolvedValue('https://id.example.com/authorize')
      openedWith({ next: '/repos' })
      const wrapper = renderWithPlugins(LoginView)
      await flushPromises()
      expect(wrapper.text()).toContain('Only the emergency account')

      await wrapper.find('[data-testid="sso-login"]').trigger('click')
      await flushPromises()
      expect(startSsoLogin).toHaveBeenCalledWith('/repos')
      expect(assign).toHaveBeenCalledWith('https://id.example.com/authorize')
      vi.unstubAllGlobals()
    })

    it('says why it failed, before and after the provider', async () => {
      vi.mocked(getSsoLoginOptions).mockResolvedValue({ button_label: 'Company', required: false })
      vi.mocked(startSsoLogin).mockRejectedValue(new Error('unreachable'))
      openedWith({ sso_error: 'not_linked' })
      const wrapper = renderWithPlugins(LoginView)
      await flushPromises()
      expect(wrapper.find('[role="alert"]').text()).toContain('No account is linked')

      await wrapper.find('[data-testid="sso-login"]').trigger('click')
      await flushPromises()
      expect(wrapper.find('[role="alert"]').text()).not.toContain('No account is linked')
    })
  })
})
