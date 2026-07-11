import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

const auth = vi.hoisted(() => ({ login: vi.fn() }));
vi.mock('../auth/AuthProvider', () => ({
  useAuth: () => auth,
}));

import Login from './Login';

let dispose: (() => void) | undefined;
afterEach(() => {
  dispose?.();
  dispose = undefined;
  auth.login.mockReset();
  document.body.replaceChildren();
});

describe('Login', () => {
  it('uses stable credential metadata and clears the password while login is pending', async () => {
    let finish!: () => void;
    auth.login.mockReturnValue(
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
    );
    const host = document.createElement('div');
    document.body.append(host);
    dispose = render(() => <Login />, host);

    const form = host.querySelector<HTMLFormElement>('#aciddog-login')!;
    const username = host.querySelector<HTMLInputElement>('#aciddog-username')!;
    const password = host.querySelector<HTMLInputElement>('#aciddog-password')!;
    expect(username.name).toBe('username');
    expect(username.autocomplete).toBe('username');
    expect(password.name).toBe('password');
    expect(password.autocomplete).toBe('current-password');

    username.value = 'wil';
    username.dispatchEvent(new InputEvent('input', { bubbles: true }));
    password.value = 'secret';
    password.dispatchEvent(new InputEvent('input', { bubbles: true }));
    form.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }));

    expect(auth.login).toHaveBeenCalledWith('wil', 'secret');
    expect(password.value).toBe('');
    finish();
    await Promise.resolve();
  });
});
