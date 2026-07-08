// App-wide auth state. Holds the JWT (mirrored to localStorage via the client)
// and exposes login/logout. Wires the client's 401 handler to logout so an
// expired token drops the user back to the login screen automatically.

import {
  createContext,
  createSignal,
  onMount,
  useContext,
  type Accessor,
  type JSX,
} from 'solid-js';

import {
  getAuthToken,
  login as apiLogin,
  setAuthToken,
  setUnauthorizedHandler,
} from '../api/client';

interface AuthContextValue {
  token: Accessor<string | null>;
  login: (user: string, pass: string) => Promise<void>;
  logout: () => void;
}

const AuthContext = createContext<AuthContextValue>();

export function AuthProvider(props: { children: JSX.Element }) {
  const [token, setToken] = createSignal<string | null>(getAuthToken());

  const logout = () => {
    setAuthToken(null);
    setToken(null);
  };

  const login = async (user: string, pass: string) => {
    const { token: t, expiresAt } = await apiLogin(user, pass);
    setAuthToken(t, expiresAt);
    setToken(t);
  };

  onMount(() => setUnauthorizedHandler(logout));

  return (
    <AuthContext.Provider value={{ token, login, logout }}>
      {props.children}
    </AuthContext.Provider>
  );
}

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error('useAuth must be used within AuthProvider');
  return ctx;
}
