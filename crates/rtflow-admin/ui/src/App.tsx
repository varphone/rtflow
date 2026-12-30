import { HashRouter, Navigate, Route, Routes } from "react-router-dom";
import { AppProvider } from "./store/AppContext";
import { OverlayProvider } from "./components/Overlays";
import { ShellLayout, ToastHost } from "./components/Shell";
import OverviewPage from "./pages/Overview";
import LivePage from "./pages/Live";
import VodPage from "./pages/Vod";
import PathsPage from "./pages/Paths";
import KeysPage from "./pages/Keys";
import ProxiesPage from "./pages/Proxies";
import SrtPage from "./pages/Srt";
import RecordingsPage from "./pages/Recordings";
import TestingPage from "./pages/Testing";
import SystemPage from "./pages/System";
import AuditPage from "./pages/Audit";
import HaPage from "./pages/Ha";

export default function App() {
  return <HashRouter>
    <AppProvider><OverlayProvider>
      <Routes>
        <Route element={<ShellLayout />}>
          <Route path="/overview" element={<OverviewPage />} />
          <Route path="/live" element={<LivePage />} />
          <Route path="/vod" element={<VodPage />} />
          <Route path="/config/paths" element={<PathsPage />} />
          <Route path="/config/keys" element={<KeysPage />} />
          <Route path="/config/proxies" element={<ProxiesPage />} />
          <Route path="/config/srt" element={<SrtPage />} />
          <Route path="/config/recordings" element={<RecordingsPage />} />
          <Route path="/testing" element={<TestingPage />} />
          <Route path="/system" element={<SystemPage />} />
          <Route path="/audit" element={<AuditPage />} />
          <Route path="/ha" element={<HaPage />} />
          <Route path="*" element={<Navigate to="/overview" replace />} />
        </Route>
      </Routes>
      <ToastHost />
    </OverlayProvider></AppProvider>
  </HashRouter>;
}
