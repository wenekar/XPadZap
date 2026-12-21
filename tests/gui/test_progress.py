"""Exercise the actual startup, confirmation, process signals, and completion UI with JSON fixtures."""
import base64
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch

here = Path(__file__).resolve().parent
sys.path.insert(0, str(here.parents[1] / 'app'))
os.environ['QT_QPA_PLATFORM'] = 'offscreen'
os.environ['XPADZAP_CORE'] = str(here / 'fakecore.sh')
os.environ['XPADZAP_NO_POPUP'] = '1'
import main
from PyQt6.QtCore import QProcess
from PyQt6.QtWidgets import QApplication, QMessageBox


class Engine(QProcess):
    """Only replace the engine boundary. Deliver final data in finished, not readyRead."""
    output = b''
    running = False
    sent = b''
    closed = False

    def write(self, data):
        assert not self.closed
        self.sent += data
        return len(data)

    def closeWriteChannel(self):
        self.closed = True

    def start(self, program, args):
        self.running = True
        if args[0] == 'status':
            self.finish(status)
        elif args[0] == 'refresh':
            self.finish({'ok': True})
        else:
            calls.append(args)

    def emit_json(self, **event):
        self.output = (json.dumps(event) + '\n').encode()
        self.readyReadStandardOutput.emit()

    def finish(self, *events, code=0, crashed=False):
        self.output = b''.join((json.dumps(event) + '\n').encode() for event in events)
        self.running = False
        self.code = code
        self.exit_status = self.ExitStatus.CrashExit if crashed else self.ExitStatus.NormalExit
        self.finished.emit(code, self.exit_status)

    def state(self):
        return self.ProcessState.Running if self.running else self.ProcessState.NotRunning

    def exitCode(self):
        return self.code

    def exitStatus(self):
        return self.exit_status

    def readAllStandardOutput(self):
        data, self.output = self.output, b''
        return data


app = QApplication([])
patch.object(main, 'QProcess', Engine).start()
patch.object(main, 'battery_state', return_value=(None, None)).start()
patch.object(main, 'inhibit_prefix', return_value=[]).start()
logs = []
patch.object(main.XPadZapApp, 'log', lambda self, text: logs.append(text)).start()
patch.object(main.XPadZapApp, 'install_signal_guard', lambda self: None).start()
patch.object(QMessageBox, 'exec').start()
patch.object(QMessageBox, 'warning').start()
critical = patch.object(QMessageBox, 'critical').start()
question = patch.object(QMessageBox, 'question', return_value=QMessageBox.StandardButton.Yes).start()
offer = dict(version='5.23.6', file=main.ONE_S_FILES['5.23.6'], downloaded=True, corrupt=False, direction='upgrade')
one = dict(bus=1, address=2, vid='045e', pid='02ea', name='One S', code='CRET', level='verified',
           firmware='3.1', driver_missing=False, readable=True, offers=[offer])
series = dict(one, pid='0b12', name='Xbox Series X|S controller (model 1914)', code='MERL', level='limited', firmware='5.23', downgrade=False,
              offers=[dict(offer, file=main.SERIES_FILE, direction='same', downloaded=False)])
identity = 'ab' * 48
one_check = ['version', '--device', '1:2:045e:02ea:3.1']
series_check = ['version', '--device', '1:2:045e:0b12:5.23']
check = one_check + ['--for-confirmation']
exact = dict(ok=True, restored=True, bus=1, address=2, code='CRET', version='3.1.1221', unfinished=False,
             parts=[dict(stage=2, version='3.1.1221'), dict(stage=4, version='3.1.152'),
                    dict(stage=3, version='3.1.1221')], identity=identity)
merl = dict(exact, code='MERL', version='5.23.6', parts=[dict(stage=2, version='5.23.6'),
            dict(stage=4, version='5.23.330'), dict(stage=3, version='5.23.6')])
OLD, NEW = '3.1.1221', '5.23.6'
unchanged = dict(ok=True, unchanged=True, version=OLD, dry_run=False, restored=True)


def stream(source=OLD, target=NEW, restarts=0, data_blocks=1):
    # api::flash reports components in image order. A restart-only BEGIN emits
    # no blocks; every successful return emits the complete matching prefix.
    stages = ([dict(stage=4, addr='0x10027000', bytes=516096, version='5.23.330'),
               dict(stage=3, addr='0x10027000', bytes=516096, version=NEW),
               dict(stage=2, addr='0x10005000', bytes=139264, version=NEW)] if target == NEW else
              [dict(stage=2, addr='0x10005000', bytes=122880, version=OLD),
               dict(stage=4, addr='0x10023000', bytes=532480, version='3.1.152'),
               dict(stage=3, addr='0x10023000', bytes=532480, version=OLD)])
    direction = 'same version, different components' if source == target else 'upgrade' if target == NEW else 'downgrade'
    events = [dict(event='plan', model=one['name'], code='CRET', file=main.ONE_S_FILES[target], sha256=main.ONE_S_SHA256[target],
                   direction=direction, unverified=False, dry_run=False, stages=stages, **{'from': source, 'to': target})]
    commits = 0 if source == target else 3
    sessions = commits + restarts + 1
    for n in range(1, sessions + 1):
        if n > 1:
            events.append(dict(event='waiting', text='Waiting for the controller to restart'))
        events.append(dict(event='session', n=n))
        for part, st in enumerate(stages, 1):
            progress = dict(stage=st['stage'], stage_no=part, stage_count=3)
            if source == target or part < n - restarts:
                events.append(dict(event='matched', **progress))
                continue
            events.append(dict(event='info', text=f"stage {st['stage']} -> {st['version']}"))
            if n > restarts:
                total = st['bytes'] // 4096
                events.extend(dict(event='block', done=i, total=total, **progress) for i in range(1, total + 1))
            break
    usb = target.rsplit('.', 1)[0]
    events.append(dict(event='verify', ok=True, restored=True, usb_version=usb, expected=usb, stages=3,
                       commits_acknowledged=commits, parts=[dict(stage=s['stage'], version=s['version']) for s in stages]))
    events.append(dict(ok=True, verified=True, restored=True, unchanged=not commits, version=target, sessions=sessions,
                       data_blocks=data_blocks, commits_acknowledged=commits))
    return events


*progress, verify, success = stream()
status, calls = {}, []


def window(device=one, *, legacy=False, **extra):
    status.clear()
    status.update(dict(devices=[device], fw_dir='/fw', version=main.APP_VERSION, protocol=2,
                       flash_enabled=True, interrupted=None), **extra)
    if legacy:
        status.pop('protocol')
    calls.clear()
    logs.clear()
    critical.reset_mock()
    question.reset_mock()
    w = main.XPadZapApp()
    w.timer.stop()
    assert not calls and not w.start_b.isEnabled()
    return w


def read(w, reply=exact, code=0, expected=check):
    assert 'restarts the controller' in w.exact_lbl.text() and 'interrupt input' in w.exact_lbl.text()
    assert 'probes reset' in w.exact_lbl.toolTip()
    w.exact_lbl.linkActivated.emit('read')
    w.read_exact_now()
    w.start_install()
    assert calls == [expected]
    w.check_proc.finish(reply, code=code)
    assert calls == [expected] and not w.ver_buf


def confirmation_check(source):
    return ['version', '--device', '1:2:045e:02ea:' + source.rsplit('.', 1)[0], '--for-confirmation']


def ready(source=OLD, target=NEW):
    w = window(dict(one, firmware=source.rsplit('.', 1)[0], downgrade=True,
                    offers=[dict(offer, version=target, file=main.ONE_S_FILES[target])]))
    read(w, exact if source == OLD else dict(exact, version=NEW, parts=merl['parts']), expected=confirmation_check(source))
    assert not w.requirements()[0]
    w.ack_cb.click()
    assert w.requirements()[0] and w.start_b.isEnabled()
    return w


def launch(source=OLD, target=NEW):
    w = ready(source, target)
    w.start_b.click()
    w.start_install()
    w.read_exact_now()
    w.start_download()
    assert calls == [confirmation_check(source), ['flash', '/fw/' + main.ONE_S_FILES[target], '--expect', target,
                                                 '--confirmed-device', f'1:2:02ea:{source}:stdin-v1']]
    assert w.flash_proc.sent == identity.encode() and w.flash_proc.closed and not w.exact
    assert identity not in str(logs) + str(calls) + str(question.call_args)
    assert question.call_count == 1
    return w, w.flash_proc


def stopped(w):
    assert w.start_mode == 'return' and w.dash_title.text() == 'Update stopped'
    assert w.pbar.value() < 100 and 'version matched' not in w.stage_lbl.text()
    assert 'Nothing was written' not in w.status_lbl.text() and not w.dash_test_b.isEnabled()
    assert critical.call_count == 1
    message = critical.call_args.args[2]
    assert 'Do not retry' in message and 'try again' not in message and 'run it again' not in message
    w.start_b.click()
    w.poll_status()
    w.read_exact_now()
    w.start_install()
    assert len(calls) == 2 and not w.resume_lbl.isHidden() and not w.start_b.isEnabled()
    return message


for device in (series, dict(series, level='verified'), dict(one, level='limited'),
               dict(one, level='unverified'), dict(one, code='MERL'), dict(one, pid='0b12')):
    w = window(device)
    assert not w.requirements()[0] and (not w.current_offer() or 'Download only' in w.fw_drop.currentText())
    if device == series:
        assert w.dl_btn.isEnabled() and 'experimental' in w.ctl_info.text()
        read(w, merl, expected=series_check)
        assert 'stage 4: 5.23.330' in w.ctl_info.text()
    w.ack_cb.setChecked(True)
    w.start_install()
    assert not question.called and not w.flash_proc
w = window(series, flash_enabled=False)
w.dl_btn.click()
w.start_download()
assert calls == [['download', main.SERIES_FILE]]
w.dl_proc.finish(dict(ok=True))
assert not w.start_b.isEnabled()
w = window(flash_enabled=False)
read(w, expected=one_check)
w.ack_cb.setChecked(True)
w.start_install()
assert calls == [one_check] and not question.called and not w.flash_enabled
assert 'identity' not in w.exact[main.dev_key(one)]
# A previous 0.1.0 override could report a clear journal, then ignore --device.
legacy = dict(legacy=True, version='0.1.0', catalogue={'source': 'built-in'}, usb_error='')
for mismatch in (dict(version='old'), dict(version=None), dict(flash_enabled=1), legacy, dict(legacy, flash_enabled=False),
                 *(dict(protocol=p) for p in (None, False, True, 0, 1, 3, 2.0, '2', [], {}))):
    w = window(**mismatch)
    with patch.object(main.PadTester, 'exec') as tester:
        w.open_tester()
        assert not tester.called
    w.read_exact_now()
    w.ack_cb.setChecked(True)
    w.start_install()
    assert not calls and not question.called and not w.flash_enabled and not w.exact
    assert w.interrupted['state'] == 'unknown' and w.exact_lbl.isHidden() and not w.test_b.isEnabled()
    assert not w.dash_test_b.isEnabled() and not w.start_b.isEnabled()
print('ok    legacy and invalid engine protocols cannot launch version, pad or flash')
for device in (dict(one, driver_missing=True), dict(one, readable=False)):
    w = window(device)
    w.read_exact_now()
    assert not calls and w.exact_lbl.isHidden()
w = window(devices=[one, series])
w.read_exact_now()
assert not calls
print('ok    manual diagnostics, read-only engine, limited/Series and driver gates')

new_file = 'CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin'
rehash = 'CRET_045E_02EA_v_5_23_6_0_h_aBVMjIDdJ_GhUh9uMgAy7OWe0v0PM28-zLKwK1ZlgCY=.bin'
newer = 'CRET_045E_02EA_v_5_24_6_0_h_8r3jk1BrWqVHpo4V2Kb1TqO-rY5BaIgdKm6NV8vYSDI=.bin'
for version, name in [('5.24.6', newer), (NEW, rehash), (NEW, main.ONE_S_FILES[OLD]), (OLD, new_file)]:
    w = window(dict(one, downgrade=True, offers=[dict(offer, version=version, file=name, from_catalogue=True)]))
    read(w)
    w.ack_cb.click()
    assert 'Download only' in w.fw_drop.currentText() and not w.start_b.isEnabled()
    w.start_install()
    assert not question.called and calls == [check]
w = window(dict(one, offers=[dict(offer, version='5.24.6', file=newer, downloaded=False)]))
assert 'Download only' in w.fw_drop.currentText() and w.dl_btn.isEnabled()
for delta in (dict(downloaded=1), dict(corrupt=True)):
    w = window(dict(one, offers=[dict(offer, **delta)]))
    read(w)
    w.ack_cb.click()
    w.start_install()
    assert not question.called and calls == [check]
print('ok    unknown versions and replacement One S files remain download-only before confirmation')


def browse(w, path):
    with patch.object(main.QFileDialog, 'getOpenFileName', return_value=(path, '')):
        w.browse_manual()
    assert w.man_proc and w.manual_result is None and not w.start_b.isEnabled() and not w.requirements()[0]
    return w.man_proc


w = ready()
w.man_cb.blockSignals(True)
w.man_cb.setChecked(True)
w.man_cb.blockSignals(False)
path = '/fw/' + new_file
other = '/elsewhere/' + new_file
valid = dict(ok=True, device='045e:02ea', version=NEW, stages=progress[0]['stages'])
invalid = dict(ok=False, notes=['wrong file'])
for first, last in [(valid, invalid), (invalid, valid)]:
    stale = browse(w, other)
    current = browse(w, path)
    current.finish(last)
    assert w.requirements()[0] is last['ok'] and w.start_b.isEnabled() is last['ok']
    shown = w.man_result.text()
    stale.finish(first)
    assert w.manual_result == dict(last, path=path) and w.man_result.text() == shown
    assert w.requirements()[0] is last['ok'] and w.start_b.isEnabled() is last['ok']
assert w.install_selection() == (path, NEW, True)
w.man_input.setText(other)
assert not w.requirements()[0]
stale = browse(w, path)
current = browse(w, path)
stale.finish(valid)
assert w.man_proc is current and w.manual_result is None and not w.requirements()[0]
current.finish(valid)
assert w.requirements()[0]
stages = valid['stages']
for file, reply, code in [(newer, dict(valid, version='5.24.6'), 0), (rehash, valid, 0),
                          (new_file, dict(valid, device='045e:0b12'), 0), (new_file, dict(valid, version=OLD), 0),
                          (new_file, dict(valid, stages=stages[1:]), 0), (new_file, dict(valid, stages=stages[::-1]), 0),
                          (new_file, dict(valid, stages=[dict(stages[0], addr='0x10005000'), *stages[1:]]), 0),
                          (new_file, dict(valid, stages=[dict(stages[0], version=NEW), *stages[1:]]), 0),
                          (new_file, dict(valid, stages=None), 0), (new_file, valid, 1)]:
    browse(w, '/fw/' + file).finish(reply, code=code)
    assert not w.start_b.isEnabled() and not w.requirements()[0]
    w.start_install()
    assert not question.called and not w.flash_proc
stale = browse(w, path)
w.man_cb.setChecked(False)
stale.finish(valid)
assert w.manual_result is None and not w.man_input.text() and w.man_result.isHidden()
assert all(args[0] in ('manual', 'version') for args in calls)
print('ok    only the current manual file check can authorize its exact One S plan and path')

for invalid in (None, 12, [], '', identity[:-1], identity + '0', 'z' * 96, identity.upper()):
    w = window()
    reply = dict(exact, identity=invalid)
    if invalid is None:
        del reply['identity']
    read(w, reply)
    assert w.full_version(one) == exact['version'] and 'Input device returned' in w.ctl_info.text()
    assert 'serial number' in w.ctl_info.text() and 'Download only' in w.fw_drop.currentText()
    assert not w.ack_cb.isEnabled()
    w.ack_cb.setChecked(True)
    w.start_install()
    assert calls == [check] and not question.called
w = ready()
status.pop('interrupted')
w.poll_status()
assert w.interrupted['state'] == 'unknown' and not w.exact and not w.test_b.isEnabled()
assert not w.dash_test_b.isEnabled() and not w.ack_cb.isChecked() and w.exact_lbl.isHidden()
w.read_exact_now()
status['interrupted'] = None
w.poll_status()
w.ack_cb.setChecked(True)
w.start_install()
assert not question.called and calls == [check] and not w.requirements()[0]
with patch.dict(os.environ, XPADZAP_CORE=''), patch.object(main, 'core_path', return_value='/target/xpadzap-readonly'):
    w = window()
    read(w, expected=one_check)
    assert not w.flash_enabled and not w.ack_cb.isEnabled()
w = window()
w.read_exact_now()
w.check_proc.errorOccurred.emit(Engine.ProcessError.ReadError)
w.check_proc.finish(exact)
assert not w.ack_cb.isEnabled() and not w.requirements()[0]
print('ok    missing/malformed identity keeps diagnostics usable; stale engine cannot approve writes')

for response, code in ((dict(exact, restored=False), 0), ({k: v for k, v in exact.items() if k != 'restored'}, 0),
                       (dict(ok=False, error='another operation is running'), 1), (exact, 1),
                       (dict(exact, bus=2), 0), (dict(exact, address=3), 0), (dict(exact, address=None), 0),
                       (dict(exact, parts=[]), 0), (dict(exact, unfinished=True), 0)):
    w = window()
    read(w, response, code)
    w.ack_cb.setChecked(True)
    w.poll_status()
    w.start_install()
    assert not w.requirements()[0] and calls == [check]
    if not response.get('restored'):
        assert 'restoration was not confirmed' in w.ctl_info.text()
    if response.get('error'):
        assert response['error'] in w.ctl_info.text()
w = window(series)
read(w, dict(merl, unfinished=True, parts=[merl['parts'][0], dict(stage=4, version='5.9.328'), merl['parts'][2]]), expected=series_check)
assert 'inconsistent' in w.ctl_info.text() and 'stage 4: 5.9.328' in w.ctl_info.text()
assert 'matches' not in w.ctl_info.text() and 'Finish' not in w.fw_drop.currentText()
print('ok    failed checks, lock refusal, incomplete versions and failed/missing restoration')

for intr in ({'state': 'running'}, {'state': 'unknown'}, {'state': 'failed'}, {'state': 'unverified', 'to': '5.23.6'},
             {}, 'invalid', False, 0, [], {'state': 'cleared'}, {'state': None}, {'error': 'missing state'}):
    w = window(series, interrupted=intr)
    for devices in ([series], [], [dict(one, firmware='5.23')]):
        status['devices'] = devices
        w.poll_status()
        w.ack_cb.setChecked(True)
        w.read_exact_now()
        w.start_install()
        assert w.exact_lbl.isHidden() and not w.resume_lbl.isHidden() and not w.requirements()[0]
        assert 'Do not retry' in w.resume_lbl.text() and 'carry on' not in w.resume_lbl.text()
        if w.interrupted['state'] in ('running', 'unknown'):
            assert 'may still be running' in w.resume_lbl.text() and 'Do not disconnect' in w.resume_lbl.text()
        assert not w.test_b.isEnabled() and not w.dash_test_b.isEnabled()
        assert not calls and not question.called
        assert w.status_lbl.text() != 'Ready'
w = ready()
status['interrupted'] = dict(state='unverified', to='3.1.1221')
w.poll_status()
assert not w.resume_lbl.isHidden() and not w.exact and not w.requirements()[0]
for previous in ('running', 'failed', 'unverified'):
    marker = dict(state=previous, to=NEW, error='private failure detail')
    w = window(interrupted=marker)
    clear = dict(status, interrupted=None)
    with patch.object(main, 'PadTester') as tester:
        for bad in ({k: v for k, v in clear.items() if k != 'interrupted'}, dict(clear, interrupted=False),
                    dict(clear, interrupted={'state': 'done'}), dict(clear, version='old'), dict(clear, flash_enabled=1),
                    {k: v for k, v in clear.items() if k != 'protocol'}, dict(clear, protocol=True), dict(clear, protocol=1)):
            status.clear()
            status.update(bad)
            w.poll_status()
            w.read_exact_now()
            w.open_tester()
            w.start_install()
            assert w.interrupted == marker and not calls and not tester.called and not question.called
            assert not w.test_b.isEnabled() and not w.dash_test_b.isEnabled() and w.exact_lbl.isHidden()
            assert marker['error'] in w.resume_lbl.text() and marker['error'] not in str(logs)
        status.update(clear, flash_enabled=False)
        w.poll_status()
        assert w.interrupted is None and w.resume_lbl.isHidden() and w.test_b.isEnabled() and not w.exact_lbl.isHidden()
w = ready()
for raw in (b'private-status-detail', b'[]', b'private-status-detail',
            b'{"devices":[],"version":"0.2.0","protocol":2,"flash_enabled":false,"interrupted":{},"interrupted":null}',
            b'{"devices":[],"version":"0.2.0","protocol":1,"protocol":2,"flash_enabled":false,"interrupted":null}'):
    p = Engine(w)
    p.output, p.code, p.exit_status = raw, 0, Engine.ExitStatus.NormalExit
    w.status_done(p)
    assert w.interrupted['state'] == 'unknown' and not w.exact and not w.test_b.isEnabled() and w.exact_lbl.isHidden()
    assert not w.dash_test_b.isEnabled() and 'private-status-detail' not in str(logs)
w.poll_status()
assert w.interrupted is None and w.test_b.isEnabled() and not w.exact
print('ok    running, failed, unverified and malformed journals survive matching or unrelated USB status')

for change in ('device', 'identity', 'engine', 'protocol', 'journal', 'file', 'cancel'):
    w = ready()
    def confirm(*args):
        w.start_install()
        w.read_exact_now()
        if change == 'device':
            status['devices'] = [dict(one, address=8)]
        elif change == 'identity':
            w.exact[main.dev_key(one)]['identity'] = 'cd' * 48
        elif change == 'engine':
            status['flash_enabled'] = False
        elif change == 'protocol':
            status.pop('protocol')
        elif change == 'journal':
            status['interrupted'] = {'state': 'running'}
        elif change == 'file':
            status['devices'] = [dict(one, offers=[dict(offer, file='other.bin')])]
        else:
            return QMessageBox.StandardButton.No
        w.poll_status()
        return QMessageBox.StandardButton.Yes
    question.side_effect = confirm
    w.start_install()
    assert calls == [check] and question.call_count == 1
    question.side_effect = None
# A genuine restart can change the address. Approval must follow the address returned
# with the proof, never the one from before the exact check.
w = window()
status['devices'] = [dict(one, address=8)]
read(w, dict(exact, address=8))
w.ack_cb.click()
w.start_install()
assert calls[-1][-1] == '1:8:02ea:3.1.1221:stdin-v1'
w.flash_proc.finish(dict(error='The controller changed after confirmation.'), code=1)
assert 'changed after confirmation' in stopped(w)
print('ok    confirmation is exclusive and rechecks device, selection, journal and consent')

for source, target, restarts, data in ((OLD, NEW, 0, 1), (NEW, OLD, 2, 290), (OLD, NEW, 3, 0)):
    w, p = launch(source, target)
    *steps, result = stream(source, target, restarts, data)
    for event in steps:
        p.emit_json(**event)
        assert w.pbar.value() < 100 and not w.flash_error
    assert w.pbar.value() == 99 and w.stage_lbl.text().count('version matched') == 3
    p.finish(result)
    assert w.pbar.value() == 100 and w.dash_title.text() == 'Update finished' and not critical.called
    assert 'Nothing was written' not in w.status_lbl.text()
w, p = launch(target=OLD)
p.finish(dict(event='info', text='The controller is already on 3.1.1221'), unchanged)
assert w.dash_title.text() == 'No change' and 'Nothing was written' in w.status_lbl.text()
assert len(calls) == 2 and question.call_count == 1 and not critical.called
w, p = launch(target=OLD)
*matched, verified_same, checked_same = stream(target=OLD, data_blocks=0)
p.finish(*matched, verified_same, checked_same)
assert w.dash_title.text() == 'No change' and not critical.called
w, p = launch()
p.finish(dict(ok=False, error='wrong source', fault=dict(code='preflight-refused', controller_state='untouched',
         detail='wrong source')), code=1)
assert 'no firmware write in this attempt' in stopped(w)
for events in ((success,), (verify,), (dict(verify, ok=False), success), (dict(verify, restored=False), success),
               (verify, dict(unchanged, verified=True, data_blocks=1)), (dict(unchanged, verified=True),),
               (dict(verify, usb_version='5.24'), success), (verify, dict(success, version='5.23.7')),
               (verify, dict(success, dry_run=True)), (verify, success, success), (verify, verify, success),
               (dict(event='session', n=1), unchanged), (verify, dict(event='waiting'), success),
               (dict(event='block'), verify, success), (dict(event='unknown'), verify, success),
               (dict(event='plan', **{'from': '5.9.0', 'to': '5.23.6'}), verify, success),
               (dict(event='verify', ok=True), success), (verify, dict(success, restored=False)),
               (verify, dict(ok=True, verified=True)), (verify, dict(ok=True, restored=True)),
               (verify, dict(success, verified=False)), (dict(unchanged, restored=False),),
               (dict(ok=True, unchanged=True, version='5.23.6'),), (dict(unchanged, ok=False),),
               (dict(unchanged, version='5.23.5'),), (dict(error='preflight refused <test>'),), ()):
    w, p = launch()
    p.finish(*events)
    text = stopped(w)
    if events and 'error' in events[0]:
        assert 'preflight refused &lt;test&gt;' in text
# Isolate contradictory results: all preceding plan and progress evidence is valid.
for key in ('sessions', 'data_blocks', 'commits_acknowledged', 'verified', 'unchanged', 'restored'):
    w, p = launch()
    p.finish(*progress, verify, {k: v for k, v in success.items() if k != key})
    stopped(w)
for delta in (dict(sessions=3), dict(sessions=4.0), dict(sessions=True), dict(commits_acknowledged=0),
              dict(commits_acknowledged=4), dict(commits_acknowledged='3'), dict(commits_acknowledged=True),
              dict(data_blocks=-1), dict(data_blocks=287), dict(data_blocks=True), dict(data_blocks=1.0),
              dict(unchanged=True, data_blocks=0), dict(unchanged=0), dict(verified=1), dict(restored=1),
              dict(dry_run=True), dict(version=OLD), dict(unverified=True), dict(error='journal cleanup failed')):
    w, p = launch()
    p.finish(*progress, verify, dict(success, **delta))
    stopped(w)
for key in ('parts', 'stages', 'commits_acknowledged', 'usb_version', 'expected', 'restored'):
    w, p = launch()
    p.finish(*progress, {k: v for k, v in verify.items() if k != key}, success)
    stopped(w)
parts = verify['parts']
for delta in (dict(stages=2), dict(parts=parts[:-1]), dict(parts=parts[::-1]), dict(parts=parts + parts[:1]),
              dict(parts=[parts[0], parts[0], parts[2]]), dict(parts=[dict(parts[0], version=NEW), *parts[1:]]),
              dict(parts=[parts[0], dict(parts[1], version='0.0.0'), parts[2]]), dict(parts=[*parts[:2], dict(parts[2], version='5.23.7')]),
              dict(parts=[*parts[:2], dict(parts[2], stage=2.0)]), dict(commits_acknowledged=0), dict(commits_acknowledged=2),
              dict(commits_acknowledged=True), dict(ok=False), dict(restored=False), dict(usb_version='5.24'), dict(expected='5.24')):
    w, p = launch()
    p.finish(*progress, dict(verify, **delta), success)
    stopped(w)
for extra in (dict(commits_acknowledged=0), dict(commits_acknowledged=1), dict(data_blocks=0), dict(data_blocks=1),
              dict(sessions=0), dict(verified=True), dict(dry_run=True), dict(dry_run=0), dict(restored=False)):
    w, p = launch(target=OLD)
    p.finish(dict(unchanged, **extra))
    stopped(w)
for events in ((verified_same, checked_same), (*matched, unchanged), (*matched, verified_same, unchanged),
               (*matched, verified_same, dict(checked_same, commits_acknowledged=1)),
               (*matched, dict(verified_same, commits_acknowledged=1), dict(checked_same, commits_acknowledged=1)),
               (*matched, verified_same, dict(checked_same, data_blocks=1)), (*matched, verified_same, dict(checked_same, unchanged=False))):
    w, p = launch(target=OLD)
    p.finish(*events)
    stopped(w)
w, p = launch()
p.finish(dict(unchanged, version=NEW))  # different approved source, no session evidence
stopped(w)
for tail in ((), (verify,), (success,), (verify, success, success), (verify, verify, success),
             (verify, dict(event='waiting', text='restart'), success), (dict(event='trace', path='/private'), verify, success)):
    w, p = launch()
    p.finish(*progress, *tail)
    stopped(w)
w, p = launch()
p.finish(*progress, verify, success, crashed=True)
stopped(w)
w, p = launch()
p.finish(*progress, verify, success, code=1)
stopped(w)
w, p = launch()
p.errorOccurred.emit(Engine.ProcessError.WriteError)
p.finish(*progress, verify, success)
assert 'interrupted' in stopped(w)
for failure in (dict(return_value=95), dict(side_effect=BrokenPipeError())):
    w = ready()
    with patch.object(Engine, 'write', **failure):
        w.start_install()
    p = w.flash_proc
    assert p.closed
    p.finish(*progress, verify, success)
    assert 'Could not send' in stopped(w)
print('ok    verified and unchanged results require complete positive evidence; no reinstall or automatic check')


plan = progress[0]
for delta in (dict(model='Other'), dict(code='MERL'), dict(unverified=True), dict(dry_run=0), dict(file='other.bin'),
              dict(sha256='00'), dict(sha256='0' * 64), dict(sha256=main.ONE_S_SHA256[OLD]), dict(direction='downgrade'), dict(to=OLD), {'from': NEW},
              dict(stages=plan['stages'][::-1]), dict(stages=plan['stages'][:-1]),
              dict(stages=[dict(plan['stages'][0], version=NEW), *plan['stages'][1:]]),
              dict(stages=[dict(plan['stages'][0], bytes=4096), *plan['stages'][1:]])):
    w, p = launch()
    p.finish(dict(plan, **delta), *progress[1:], verify, success)
    stopped(w)
for event, changes in (('plan', ()), ('session', (dict(n=True), dict(n=2))), ('waiting', ()),
                       ('matched', (dict(stage=2), dict(stage_no=3), dict(stage_count=4))),
                       ('block', (dict(stage=3), dict(stage_no=True), dict(stage_count=2), dict(total=1),
                                  dict(done=0), dict(done=2), dict(done=True), dict(done=127)))):
    i = next(i for i, e in enumerate(progress) if e['event'] == event)
    for replacement in ([], [progress[i], progress[i]], *([dict(progress[i], **delta)] for delta in changes)):
        w, p = launch()
        p.finish(*progress[:i], *replacement, *progress[i + 1:], verify, success)
        stopped(w)
for bad in (b'not json\n', b'{"event":"info","text":"\\xff"}\n', b'{"ok":false,"ok":true}\n'):
    w, p = launch()
    p.output = bad
    p.readyReadStandardOutput.emit()
    p.finish(*progress, verify, success)
    stopped(w)
w, p = launch(target=OLD)
p.output = b'{"ok":false,"ok":true,"unchanged":true,"version":"3.1.1221","dry_run":false,"restored":true}\n'
p.readyReadStandardOutput.emit()
p.finish()
stopped(w)
print('ok    plan, session, block and match evidence must agree in order, count, type and value')


# Exercise the renderer independently of completion. The One S engine cannot
# legitimately finish after a reordered or repeated block stream (tested above).
def block(part, done):
    w.show_part_progress(dict(event='block', stage_no=part, stage=(2, 4, 3)[part - 1], stage_count=3, done=done, total=10))
    return w.pbar.value()


w, p = launch(NEW, OLD)
p.emit_json(**stream(NEW, OLD)[0])
assert block(2, 10) == 33
assert 'Part 1 of 3 (stage 2): waiting' in w.stage_lbl.text()
assert 'version matched' not in w.stage_lbl.text()
w.show_part_progress(dict(event='matched', stage_no=2, stage=4, stage_count=3))
assert 'Part 2 of 3 (stage 4): version matched' in w.stage_lbl.text()
assert block(3, 5) == 50
assert block(3, 1) == 50  # restart; rechecking blocks
assert block(3, 10) == 66
p.finish(dict(error='lost after stage 3', fault=dict(code='not-kept', stage=4, controller_state='earlier-parts-done')))
assert 'Part 2 of 3 (stage 4): stopped' in w.stage_lbl.text()
assert 'stage 3): stopped' not in w.stage_lbl.text()
stopped(w)
w, p = launch(NEW, OLD)
p.emit_json(**stream(NEW, OLD)[0])
assert block(2, 10) == 33 and block(3, 10) == 66 and block(1, 1) == 70 and block(1, 10) == 99
p.finish(dict(verify, ok=False, usb_version='5.9'), dict(ok=True, verified=False))
stopped(w)
print('ok    reordered parts, retries, lost stage 4 after stage 3, no premature 100%')

# A skipped block still produces a progress event. Neither a subsequent matching read
# nor an old engine's contradictory 'unchanged' result can turn this into a success.
for disposition in ('lost', 'unchanged', 'contradiction'):
    w, p = launch()
    i = next(i for i, e in enumerate(progress) if e['event'] == 'waiting')
    for e in progress[:i]:
        p.emit_json(**e)
    assert not w.flash_error and w.pbar.value() == 33
    fault = dict(code='not-in-progress', stage=4, status=9, controller_state='commit-uncertain', detail='commit failed')
    if disposition != 'unchanged':
        p.emit_json(event='fault', fault=fault)
    if disposition == 'lost':
        p.finish(dict(error='commit failed', fault=fault), code=1)
    else:
        p.finish(*progress[i:], verify, dict(success, unchanged=True, data_blocks=0) if disposition == 'unchanged' else success)
    text = stopped(w)
    assert 'Keep the controller connected' in text and 'Do not reset' in text
    if disposition != 'unchanged':
        assert 'status 9' in text and 'commit-uncertain' in text
print('ok    block progress plus status 9 or contradictory no-write completion always stops')

for code in ('no-answer', 'data-stalled', 'link-error', 'bad-reply', 'identity-mismatch', 'begin-refused',
             'component-in-use', 'hash-refused', 'block-rejected', 'commit-unexpected', 'not-kept',
             'restart-loop', 'too-many-sessions', 'stopped', 'inconsistent-stages', 'verify-failed',
             'preflight', 'unknown'):
    fault = dict(code=code, stage=4, status=9, detail='real refusal', advice='Unplug and run it again.',
                 controller_state='untouched' if code == 'preflight' else 'part-partially-written')
    w, p = launch()
    p.emit_json(event='fault', fault=fault)
    p.finish(dict(ok=False, error='raw reason', fault=fault), code=1)
    message = stopped(w)
    w = window(series, interrupted=dict(state='failed', to='5.23.6', fault=fault, error='raw reason'))
    w.read_exact_now()
    assert not calls
    for text in (message, w.resume_lbl.text()):
        assert all(s in text for s in (code, 'real refusal', 'raw reason', 'stage 4', 'status 9', fault['controller_state']))
        assert 'run it again' not in text and 'Do not retry' in text
        assert ('no firmware write in this attempt' in text) == (code == 'preflight')
        assert ('independent recovery' in text) == (code != 'preflight')
print('ok    structured faults and stale retry advice through both completion and startup handlers')

w = window()
read(w, dict(ok=False, restored=True, error='private-query-detail'), code=1)
assert 'private-query-detail' in w.ctl_info.text() and 'private-query-detail' not in str(logs)
w, p = launch()
p.emit_json(**plan)
p.emit_json(event='session', n=1)
p.emit_json(event='info', text='private-info-detail')
p.emit_json(event='trace', path='/private/trace-path')
fault = dict(code='preflight-refused', controller_state='untouched', detail='private-reply-detail')
p.emit_json(event='fault', fault=fault)
p.finish(dict(ok=False, error='private-error-detail', fault=fault), code=1)
message = stopped(w)
assert 'no firmware write in this attempt' not in message and 'Keep the controller connected' in message
for detail in ('private-error-detail', 'private-reply-detail', '/private/trace-path'):
    assert detail in message and detail in w.resume_lbl.text() and detail not in str(logs)
assert 'private-info-detail' not in str(logs) and identity not in str(logs)
print('ok    private query, fault and trace details stay out of ordinary GUI logs')

# Protocol 2 Series 1914. Keep this fixture independent of the GUI's pinned plan.
series_file = 'MERL_045E_0B12_v_5_23_6_0_h_jC-y7nRWRtQCHQCyi2rv6xtQpgikM6JG0r6lYE3A5pM=.bin'
series_offer = dict(offer, file=series_file, from_catalogue=False)
source = dict(series, firmware='5.9', offers=[series_offer])
source_check = ['version', '--device', '1:2:045e:0b12:5.9', '--for-confirmation']
source_parts = [dict(stage=2, version='5.9.2709'), dict(stage=4, version='5.9.328'), dict(stage=3, version='5.9.2709')]
source_read = dict(merl, version='5.9.2709', parts=source_parts)
series_stages = [dict(stage=2, addr='0x10005000', bytes=139264, version='5.23.6'),
                 dict(stage=4, addr='0x10027000', bytes=516096, version='5.23.330'),
                 dict(stage=3, addr='0x10027000', bytes=516096, version='5.23.6')]
series_manual = dict(ok=True, version='5.23.6', device='045e:0b12', stages=series_stages,
                     notes=['Approved file, checksum and layout. This is not a device preflight.'])


def series_stream(order=(4, 3, 2), restart=True):
    digest = base64.urlsafe_b64decode('jC-y7nRWRtQCHQCyi2rv6xtQpgikM6JG0r6lYE3A5pM=').hex()
    events = [dict(event='plan', code='MERL', model=source['name'], file=series_file, sha256=digest,
                   direction='upgrade', unverified=True, dry_run=False, stages=series_stages,
                   **{'from': '5.9.2709', 'to': '5.23.6'})]
    committed = []
    numbers = {2: 1, 4: 2, 3: 3}
    for n, stage in enumerate(([None] if restart else []) + list(order) + ['done'], 1):
        if n > 1:
            events.append(dict(event='waiting', text='Waiting for the controller to restart'))
        events.append(dict(event='session', n=n))
        for part in numbers:
            if part in committed:
                events.append(dict(event='matched', stage=part, stage_no=numbers[part], stage_count=3))
        if stage == 'done':
            break
        events.append(dict(event='info', text='Checking component versions'))
        if stage is None:
            continue  # restart before any DATA or COMMIT
        total = 34 if stage == 2 else 126
        events.extend(dict(event='block', stage=stage, stage_no=numbers[stage], stage_count=3, done=i, total=total)
                      for i in range(1, total + 1))
        committed.append(stage)
    events.append(dict(event='verify', stages=3, usb_version='5.23', expected='5.23', ok=True, restored=True,
                       commits_acknowledged=3, parts=merl['parts']))
    events.append(dict(ok=True, verified=True, restored=True, unchanged=False, version='5.23.6', sessions=n,
                       data_blocks=227, commits_acknowledged=3))
    return events


def series_ready(device=source):
    w = window(device)
    assert not w.ack_cb.isEnabled() and 'independent recovery' in w.ack_label.text()
    read(w, source_read, expected=source_check)
    assert w.ack_cb.isEnabled() and not w.start_b.isEnabled()
    w.ack_cb.click()
    return w


def series_launch(w=None, path='/fw/' + series_file, address=2):
    w = w or series_ready()
    assert w.requirements()[0] and w.start_b.isEnabled() and 'Experimental' in w.start_b.text()
    w.start_b.click()
    assert question.call_count == 1 and question.call_args.args[-1] == QMessageBox.StandardButton.No
    for phrase in ('Series 1914', '5.9.2709', '5.23.6', 'six', 'not a one-pass', 'independent recovery', 'awake'):
        assert phrase in question.call_args.args[2]
    assert calls[-1] == ['flash', path, '--expect', '5.23.6', '--confirmed-device', f'1:{address}:0b12:5.9.2709:stdin-v1',
                         '--experimental-series-1914', '--allow-unverified']
    assert w.flash_proc.sent == identity.encode() and w.flash_proc.closed and not w.exact
    assert identity not in str(calls) + str(logs) + str(question.call_args)
    return w, w.flash_proc


for proof in (None, identity):
    w = window(source)
    read(w, dict(source_read, protection_unavailable=True, identity=proof), expected=source_check)
    assert 'identity' not in w.exact[main.dev_key(source)]
    assert not w.ack_cb.isEnabled() and not w.start_b.isEnabled()
    assert '/var/lib/xpadzap' in w.ctl_info.text() and 'write protection' in w.requirements()[1]
    w.start_install()
    assert not question.called and calls == [source_check]
print('ok    unavailable write protection blocks even a contradictory Series proof')

need_download = dict(source, offers=[dict(series_offer, downloaded=False)])
for events in ([], [dict(ok=1)], [dict(ok=True), dict(error='failed')], [dict(done=400, total=400)]):
    w = series_ready(need_download)
    w.dl_btn.click()
    w.dl_proc.finish(*events)
    assert critical.called and w.pbar.value() < 100 and not w.start_b.isEnabled()
    assert calls == [source_check, ['download', series_file]]
w = series_ready(need_download)
assert w.dl_btn.isEnabled() and not w.start_b.isEnabled()
w.dl_btn.click()
assert calls == [source_check, ['download', series_file]]
w.dl_proc.emit_json(done=200, total=400)
assert w.pbar.value() == 50 and not w.start_b.isEnabled()
status['devices'] = [source]
w.dl_proc.finish(dict(done=400, total=400), dict(ok=True))
w, p = series_launch(w)
*steps, checked, result = series_stream()
last = 0
for event in steps + [checked]:
    p.emit_json(**event)
    assert not w.flash_error and last <= w.pbar.value() < 100
    last = w.pbar.value()
    if event.get('done') == 1:
        step = (4, 3, 2).index(event['stage']) + 1
        assert f"Part {step} of 3 (stage {event['stage']})" in w.stage_lbl.text() and w.stage_cur == event['stage_no']
        assert f"part {step} of 3" in w.status_lbl.text()
assert last == 99 and w.stage_lbl.text().count('version matched') == 3
p.finish(result)
assert w.dash_title.text() == 'Update finished' and w.pbar.value() == 100 and not critical.called
assert w.dash_test_b.isEnabled() and 'Input device returned' in w.status_lbl.text()
assert '3 commits acknowledged, 227 data blocks sent in 5 sessions' in str(logs)
assert '5.23.330' in w.stage_lbl.text() and '3 commits' in w.stage_lbl.text()
print('ok    pinned Series download, exact consent, stdin proof and deferred 4/3/2 update with restart and ordered verification')

w = window(source)
status['devices'] = [dict(source, address=8)]
read(w, dict(source_read, address=8), expected=source_check)
w.ack_cb.click()
w.man_cb.blockSignals(True)
w.man_cb.setChecked(True)
w.man_cb.blockSignals(False)
manual_path = '/chosen folder/' + series_file
for name, reply in [(series_file, dict(series_manual, device='045e:02ea')), (new_file, series_manual),
                    ('renamed.bin', series_manual), (series_file, dict(series_manual, version='5.23.7')),
                    (series_file, dict(series_manual, stages=series_stages[1:] + series_stages[:1])),
                    (series_file, dict(series_manual, stages=[dict(stage=1), *series_stages])),
                    (series_file, dict(series_manual, stages=[*series_stages[:2], dict(series_stages[2], bytes=4096)]))]:
    browse(w, '/selected/' + name).finish(reply)
    w.start_install()
    assert not question.called and not w.start_b.isEnabled() and not w.manual_result['ok']
browse(w, manual_path).finish(series_manual)
w, p = series_launch(w, path=manual_path, address=8)
p.finish(*series_stream(restart=False))
assert w.pbar.value() == 100 and not critical.called
print('ok    Series manual file requires original name and writable manifest, binding to the checked return address')

for delta in (dict(downgrade=True), dict(downgrade=0), dict(level='verified'), dict(level='unverified'),
              dict(code='CRET'), dict(pid='02ea'), dict(name='Elite'), dict(firmware='5.23'), dict(firmware='5.13')):
    device = dict(source, **delta)
    w = window(device)
    read(w, source_read, expected=['version', '--device', main.device_selection(device)])
    w.ack_cb.setChecked(True)
    w.start_install()
    assert not question.called and not w.start_b.isEnabled() and not w.ack_cb.isEnabled()
for delta in (dict(restored=False), dict(unfinished=True), dict(unfinished=0), dict(code='CRET'), dict(bus=2),
              dict(identity=None), dict(identity='A' * 96), dict(identity='f' * 95), dict(version='5.9.2708'),
              dict(parts=source_parts[::-1]), dict(parts=source_parts[:2]), dict(parts=merl['parts']),
              dict(parts=[source_parts[0], merl['parts'][1], merl['parts'][2]]),
              dict(parts=[source_parts[0], dict(stage=4, version='5.9.329'), source_parts[2]]),
              dict(parts=[*source_parts[:2], dict(stage=3, version='0.0.0')])):
    w = window(source)
    read(w, dict(source_read, **delta), expected=source_check)
    assert not w.ack_cb.isEnabled()
    w.ack_cb.setChecked(True)
    w.start_install()
    assert not question.called and not w.start_b.isEnabled()
for delta in (dict(file=new_file), dict(file=series_file.replace('jC-', 'xC-')), dict(version='5.24.6'),
              dict(corrupt=True), dict(downloaded=1)):
    w = series_ready(dict(source, offers=[dict(series_offer, **delta)]))
    w.start_install()
    assert not question.called and not w.start_b.isEnabled()
w = window(source, flash_enabled=False)
read(w, source_read, expected=source_check[:-1])
assert not w.ack_cb.isEnabled() and 'identity' not in w.exact[main.dev_key(source)]
for change in (dict(flash_enabled=False), dict(protocol=1), dict(interrupted={'state': 'running'}),
               dict(devices=[source, dict(one, address=3)]), dict(devices=[dict(source, address=7)]),
               dict(devices=[dict(source, downgrade=True)])):
    w = series_ready()
    def invalidate(*args):
        status.update(change)
        w.poll_status()
        return QMessageBox.StandardButton.Yes
    question.side_effect = invalidate
    w.start_install()
    question.side_effect = None
    assert calls == [source_check] and not w.exact.get(main.dev_key(source), {}).get('identity')
print('ok    Series source, proof, status, model, file, protocol and confirmation changes fail closed')

# A timer can start a status process inside the nested confirmation dialog.
for outcome in ('unchanged', 'replaced', 'failed', 'interrupted', 'expired', 'suspend', 'shutdown'):
    w = series_ready()
    def poll_during_dialog(*args):
        with patch.object(Engine, 'start', lambda self, program, args: setattr(self, 'running', True)):
            w.poll_status()
        return QMessageBox.StandardButton.Yes
    question.side_effect = poll_during_dialog
    with patch.object(main.time, 'clock_gettime', return_value=100.0) as clock:
        w.start_install()
        clock.assert_called_once_with(main.time.CLOCK_BOOTTIME)
    question.side_effect = None
    assert calls == [source_check] and w.pending_install and w.flash_proc is None
    if outcome == 'replaced':
        status['devices'] = [dict(source, address=22)]
    elif outcome == 'interrupted':
        status['interrupted'] = dict(state='running')
    elif outcome == 'expired':
        w.pending_install = (0, w.pending_install[1])
    elif outcome == 'shutdown':
        w.quit_after = True
    with patch.object(main.time, 'clock_gettime', return_value=7300.0 if outcome == 'suspend' else 101.0):
        w.status_proc.finish(status, code=int(outcome == 'failed'))
    assert w.pending_install is None
    if outcome == 'unchanged':
        assert question.call_count == 1 and w.flash_proc.sent == identity.encode()
        w.flash_proc.finish(*steps, checked, result)
        assert w.pbar.value() == 100
    else:
        assert calls == [source_check] and w.flash_proc is None
print('ok    a pending poll delays consent only until fresh matching status, never across shutdown, suspend or expiry')

w = series_ready()
with patch.object(main.time, 'clock_gettime', side_effect=[100.0, 7300.0]):
    w.start_install()
assert w.flash_proc.closed and not w.flash_proc.sent and not w.flash_confirmed
w.flash_proc.finish(dict(error='missing or invalid device confirmation'), code=2)
stopped(w)
print('ok    suspend during engine startup closes the pipe without proof')

w, p = series_launch()
status['interrupted'] = dict(state='running', to=NEW)
fault = dict(code='bad-reply', stage=4, controller_state='part-partially-written', detail='private fault')
p.finish(*steps[:2], dict(event='trace', path='/private/trace-path'), dict(event='fault', fault=fault),
         dict(error='private failure', fault=fault, record_saved=False), code=1)
message = stopped(w)
assert 'Could not save' in message and 'may still be running' in w.resume_lbl.text()
for detail in ('Could not save', 'private fault', 'private failure', '/private/trace-path', 'stage 4'):
    assert detail in w.resume_lbl.text()
assert 'private fault' not in str(logs) and '/private/trace-path' not in str(logs)
print('ok    active journal warning and unsaved local fault details both survive polling')

for delta in (dict(unverified=False), dict(unverified=1), dict(model='One S'), dict(code='CRET'), dict(sha256='0' * 64),
              dict(file=new_file), dict(dry_run=True), dict(stages=series_stages[::-1]), {'from': '5.9.2708'}):
    w, p = series_launch()
    p.finish(dict(steps[0], **delta), *steps[1:], checked, result)
    stopped(w)
for order in ((2, 4, 3), (4, 2, 3), (3, 4, 2)):
    w, p = series_launch()
    p.finish(*series_stream(order))
    stopped(w)
for kind, stage, change in [('matched', 4, dict(stage=2, stage_no=1)), ('matched', 3, dict(stage_no=2)),
                            ('block', 4, dict(stage_no=1)), ('block', 3, dict(total=34)), ('block', 2, dict(stage_no=3))]:
    index = next(i for i, event in enumerate(steps) if event['event'] == kind and event['stage'] == stage)
    for replacement in ([], [dict(steps[index], **change)]):
        w, p = series_launch()
        p.finish(*steps[:index], *replacement, *steps[index+1:], checked, result)
        stopped(w)
for suffix in ([result], [checked], [checked, result, result], [dict(unchanged, version=NEW)],
               [dict(checked, parts=source_parts), result], [dict(checked, parts=merl['parts'][::-1]), result],
               [dict(checked, commits_acknowledged=2), dict(result, commits_acknowledged=2)],
               [dict(checked, restored=False), result], [dict(checked, ok=False), result],
               [checked, dict(result, unchanged=True)], [checked, dict(result, commits_acknowledged=1)],
               [checked, dict(result, data_blocks=287)], [checked, dict(result, sessions=4)],
               [checked, dict(result, verified=False)], [checked, dict(result, restored=False)]):
    w, p = series_launch()
    p.finish(*steps, *suffix)
    stopped(w)
print('ok    no Series green result for reordered writes, wrong manifest indices, lost matches, incomplete checks or contradictory totals')
