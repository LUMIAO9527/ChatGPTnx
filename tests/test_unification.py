"""Single-panel migration and automatic-resume results, using synthetic data only."""
from pathlib import Path
import json,sys,tempfile,threading,time,unittest
from unittest.mock import Mock,patch
ROOT=Path(__file__).resolve().parents[1];sys.path.insert(0,str(ROOT/'src'));sys.path.insert(0,str(ROOT/'tools'))
from nx.storage import State,Paths,atomic_bytes
from nx.settings import normalize_settings,valid_setting
from build import panel
from screen_catalog import CASES
THREAD='67cc833f-6330-5bae-a638-9232b5ddfa21';TURN='42d1e863-8084-556e-a03c-d7c800c7055b'

class SinglePresentationTests(unittest.TestCase):
 def test_no_compact_or_manual_routes_or_buttons_in_product(self):
  html=panel()
  for marker in ('compact-panel','compact-home','compact-confirm','tray-accounts','full-panel','resume-manual','copy-resume-message','panel_mode'):
   with self.subTest(marker=marker):self.assertNotIn(marker,html)
 def test_catalog_only_single_panel_states(self):
  for c in CASES:
   self.assertNotIn('compact',c['query']);self.assertNotIn('compact',c['expected']);self.assertNotIn('手动接续',c['label'])
 def test_normalizing_legacy_modes_preserves_other_preferences(self):
  for old in ('compact','full',None):
   actual=normalize_settings({'panel_mode':old,'appearance':'dark','resume_message':'继续核对','auto_relay':True})
   self.assertNotIn('panel_mode',actual);self.assertEqual(actual['appearance'],'dark');self.assertEqual(actual['resume_message'],'继续核对');self.assertTrue(actual['auto_relay'])
   self.assertFalse(valid_setting('panel_mode',old))
 def test_real_state_upgrade_and_save_drop_removed_key(self):
  with tempfile.TemporaryDirectory() as d:
   paths=Paths(Path(d),Path(d)/'home');paths.data.mkdir(parents=True,exist_ok=True)
   # Derive the current metadata filename from State rather than assume a legacy filename.
   st=State(paths);st.update(settings={'**':'ignored','panel_mode':'compact','appearance':'dark','notify_low':True})
   loaded=State(paths);self.assertNotIn('panel_mode',loaded.get('settings'));self.assertEqual(loaded.get('settings')['appearance'],'dark');self.assertTrue(loaded.get('settings')['notify_low'])
 def test_real_state_upgrade_keeps_auto_relay_and_terminal_directory(self):
  with tempfile.TemporaryDirectory() as d:
   paths=Paths(Path(d),Path(d)/'home');paths.data.mkdir(parents=True,exist_ok=True)
   st=State(paths);st.update(settings={'auto_relay':True,'terminal_profiles':'D:\\Codex-Profiles','orca_relay':True})
   loaded=State(paths);settings=loaded.get('settings')
   self.assertNotIn('orca_relay',settings);self.assertTrue(settings['auto_relay']);self.assertEqual(settings['terminal_profiles'],'D:\\Codex-Profiles')
 def test_unicode_message_policy_keeps_valid_scalar_text(self):
  self.assertTrue(valid_setting('resume_message','继续 🙂'))
  for bad in ('x\ny','继续\x00','\ud800',' x', 'x'*201):self.assertFalse(valid_setting('resume_message',bad))

class NativeSourceBoundariesTests(unittest.TestCase):
 def test_native_helper_has_no_editor_write_or_clipboard_path(self):
  s=(ROOT/'src/continue_in_desktop.ps1').read_text(encoding='utf-8-sig')
  for forbidden in ('.SetValue(', 'Set-Clipboard', 'Start-Process', 'SendKeys', 'codex://'):
   self.assertNotIn(forbidden,s)
  self.assertNotIn('Assert-EmptyComposer $composer',s);self.assertNotIn('Assert-CollapsedCaret $composer',s)
  self.assertNotIn('KEYBDINPUT',s);self.assertNotIn('Send-ResumeMessage',s)
 def test_automatic_navigation_waits_for_idle_but_explicit_open_is_separate(self):
  s=(ROOT/'src/continue_in_desktop.ps1').read_text(encoding='utf-8-sig')
  start=s.index("# Select the unique sidebar entry")
  self.assertNotIn("-not $NavigateOnly -and -not [NXResumeWindow]::Idle()",s[start:])
 def test_unused_input_lock_is_removed(self):
  s=(ROOT/'src/continue_in_desktop.ps1').read_text(encoding='utf-8-sig')
  self.assertNotIn('class NXInputGuard',s)
  self.assertNotIn('Process.GetCurrentProcess().Kill()',s)
if __name__=='__main__':unittest.main()
