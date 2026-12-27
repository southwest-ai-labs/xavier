import { Info, KeyRound, LogOut, Shield } from "lucide-react";
import { motion } from "motion/react";
import type React from "react";
import { useState } from "react";
import ParticleBackground from "../components/ParticleBackground";
import { useAuthStore } from "./AuthProvider";

export const MasterKeyPage: React.FC = () => {
  const [isLoggingOut, setIsLoggingOut] = useState(false);
  const logout = useAuthStore((state) => state.logout);

  const handleLogout = async () => {
    setIsLoggingOut(true);
    try {
      await logout();
    } finally {
      setIsLoggingOut(false);
      window.location.hash = "#/login";
    }
  };

  return (
    <div className="w-full h-screen bg-[#050505] flex items-center justify-center text-white font-mono relative overflow-hidden">
      <ParticleBackground />
      <motion.div
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        className="z-10 bg-black/60 backdrop-blur-md p-8 rounded-2xl border border-white/10 max-w-md w-full"
      >
        <div className="flex items-center gap-3 mb-6">
          <div className="p-2 bg-emerald-500/10 rounded-lg border border-emerald-500/20">
            <Shield className="text-emerald-400" size={24} />
          </div>
          <h1 className="text-xl font-bold tracking-widest text-emerald-400 uppercase">
            Master Key
          </h1>
        </div>

        <p className="text-xs opacity-60 mb-6 leading-relaxed uppercase tracking-widest">
          The master key encrypts your entire local memory. Lose it, and your
          data is gone forever.
        </p>

        <div className="flex flex-col gap-4">
          <div
            role="status"
            data-testid="master-key-unavailable-notice"
            className="bg-amber-500/5 border border-amber-500/20 rounded-xl p-5 flex items-start gap-3"
          >
            <Info className="w-4 h-4 text-amber-400 shrink-0 mt-0.5" />
            <div className="space-y-1.5">
              <h2 className="text-xs font-bold uppercase tracking-widest text-amber-300">
                Export &amp; Import Unavailable
              </h2>
              <p className="text-[11px] text-white/70 leading-relaxed">
                Master Key export and import are not yet supported on this
                daemon version. Use 2FA Backup Codes to keep recovery access to
                your operator account.
              </p>
            </div>
          </div>

          <div className="bg-white/5 border border-white/10 rounded-xl p-6 flex flex-col gap-4">
            <h3 className="text-xs font-bold uppercase tracking-widest text-white/80">
              Account Recovery
            </h3>
            <p className="text-[10px] text-white/40 uppercase leading-relaxed">
              Generate or review one-time 2FA backup codes for signing back in
              if you lose your authenticator device.
            </p>
            <button
              type="button"
              onClick={() => {
                window.location.hash = "#/2fa/backup";
              }}
              data-testid="open-backup-codes-button"
              className="flex items-center justify-center gap-2 w-full py-3 bg-emerald-500/15 border border-emerald-500/30 text-emerald-300 hover:bg-emerald-500/25 rounded-lg text-xs font-bold transition-all uppercase tracking-widest cursor-pointer"
            >
              <KeyRound size={16} /> Open Backup Codes
            </button>
          </div>

          <div className="bg-white/5 border border-white/10 rounded-xl p-6 flex flex-col gap-4">
            <h3 className="text-xs font-bold uppercase tracking-widest text-white/80">
              Session
            </h3>
            <p className="text-[10px] text-white/40 uppercase">
              End this session on this device. You'll need your password (and
              2FA code, if enabled) to sign back in.
            </p>
            <button
              type="button"
              onClick={handleLogout}
              disabled={isLoggingOut}
              data-testid="logout-button"
              className="flex items-center justify-center gap-2 w-full py-3 border border-red-500/30 text-red-400 hover:bg-red-500/10 rounded-lg text-xs font-bold transition-all uppercase tracking-widest disabled:opacity-50 cursor-pointer"
            >
              <LogOut size={16} /> {isLoggingOut ? "SIGNING OUT..." : "LOG OUT"}
            </button>
          </div>
        </div>

        <div className="mt-8">
          <button
            type="button"
            onClick={() => {
              window.location.hash = "#/";
            }}
            className="text-[10px] text-white/40 hover:text-emerald-400 transition-colors uppercase tracking-widest cursor-pointer"
          >
            Return to dashboard
          </button>
        </div>
      </motion.div>
    </div>
  );
};
