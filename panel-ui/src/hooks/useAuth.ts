import { useShallow } from "zustand/react/shallow";
import { useAuthStore } from "../auth/AuthProvider";

export const useAuth = () => {
  return useAuthStore(
    useShallow((state) => ({
      user: state.user,
      isAuthenticated: state.isAuthenticated,
      requires2FA: state.requires2FA,
      login: state.login,
      logout: state.logout,
      register: state.register,
    }))
  );
};
