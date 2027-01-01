use super::*;

fn begin_without_product(p: &mut Place, reserved: &Dispatch) -> (Dispatch, String) {
    assert!(p.store.begin_dispatch_launch(&reserved.id).unwrap());
    let running = p.store.claim_dispatch(&reserved.id, std::process::id(), "").unwrap().unwrap();
    let (ids, texts): (Vec<_>, Vec<_>) = p.store.worker_inputs(&running).unwrap().into_iter().unzip();
    let prompt = run::begin(&mut p.store, &running, &ids, || Ok(text::prompt(&running, false, &texts))).unwrap();
    p.store.save_conversation(&running, "c1").unwrap();
    (running, prompt)
}

fn nonzero_exit(p: &mut Place, running: &Dispatch) -> Dispatch {
    let folder = p.workers.folder(&running.id);
    fs::create_dir_all(&folder).unwrap();
    let response = Response { conversation: Some("c1".into()), ..Response::default() };
    run::conclude(&mut p.store, running, &folder, &response, Some(23)).unwrap();
    let ended = p.store.dispatch(&running.id).unwrap();
    assert_eq!((ended.state, ended.error.as_deref(), ended.exit_code), (DispatchState::Failed, Some("nonzero_exit"), Some(23)));
    ended
}

fn assert_unpresented(p: &Place, event: &str) {
    let delivery = p.store.event(event).unwrap().delivery.unwrap();
    assert_eq!(
        (delivery.presented_at.is_some(), delivery.received_at.is_some(), delivery.handled_at.is_some()),
        (false, false, false), "(presented, received, handled) for {event}"
    );
}

fn correct(p: &mut Place, parent: &str, request_event: &str, key: &str, body: &str) -> Event {
    let send = crate::store::Send {
        to: parent.into(), key: key.into(), text: body.into(), corrects: Some(request_event.into()), ..Default::default()
    };
    p.store.send(&Principal::Human, Channel::Tui, &send).unwrap().event
}

// 本番の worker_send の引数解決と、CLI と共通の予約を通す。製品の照合と起動はしない。
fn reserve_send(p: &mut Place, claim: &Claim, worker: &str, request: &str, prompt: &str) -> (Call, Dispatch) {
    let input = json!({"worker_id": worker, "request_id": request, "prompt": prompt});
    let call = p.plan(claim, "worker_send", input);
    let order = order_of(&p.store, claim, &call).unwrap();
    let (dispatch, new) = p.reserve(&order).unwrap();
    assert!(new);
    (call, dispatch)
}

fn no_automatic_continuation(p: &mut Place, attempts: usize) {
    assert!(p.store.pending_workers().unwrap().is_empty());
    p.store = Store::open(&p.workers.paths).unwrap();
    p.workers.reconcile(&mut p.store).unwrap();
    assert!(p.store.pending_workers().unwrap().is_empty());
    assert!(p.store.reserved_dispatches().unwrap().is_empty());
    assert_eq!(p.store.dispatches(None, Some(&p.parent)).unwrap().len(), attempts);
}

#[test]
fn unpresented_parent_correction_survives_nonzero_exit_without_retry() {
    let mut p = Place::new();
    let parent = p.parent.clone();
    let initial = "赤で作る";
    let (request_event, parent_request) = p.ask(&parent, initial);
    let claim = p.begin(&parent);
    let mut input = work();
    input["prompt"] = json!(initial);
    let reserved = p.employ(&claim, input).unwrap();
    assert_eq!(reserved.for_request.as_deref(), Some(parent_request.as_str()));
    let asked = p.store.event(reserved.request_event.as_deref().unwrap()).unwrap();

    let (running, handed_off) = begin_without_product(&mut p, &reserved);
    assert!(handed_off.ends_with(initial));
    assert!(p.store.event(&asked.id).unwrap().delivery.unwrap().presented_at.is_some());

    let original = "青で作る\n  画面だけ変える";
    let source = correct(&mut p, &parent, &request_event, "change-after-start", original);
    assert_eq!(source.request_id.as_deref(), Some(parent_request.as_str()));
    let pending = p.store.worker_inputs(&running).unwrap();
    assert_eq!(pending.len(), 1);
    let correction = p.store.event(&pending[0].0).unwrap();
    assert_eq!(correction.kind, EventKind::Correction);
    assert_eq!(correction.request_id, asked.request_id);
    assert_eq!(correction.reply_to.as_deref(), Some(source.id.as_str()));
    assert_eq!(correction.corrects.as_deref(), Some(asked.id.as_str()));
    assert_eq!(correction.body, original);
    assert!(!handed_off.contains(original));
    assert_unpresented(&p, &correction.id);

    let ended = nonzero_exit(&mut p, &running);
    let failures: Vec<_> = p.told().into_iter().filter(|e| e.kind == EventKind::Failed).collect();
    assert_eq!(failures.len(), 1);
    let failure = &failures[0];
    assert_eq!(ended.end_event.as_deref(), Some(failure.id.as_str()));
    assert_eq!(failure.request_id.as_deref(), Some(parent_request.as_str()));
    assert_eq!(failure.reply_to.as_deref(), Some(asked.id.as_str()));
    assert!(failure.body.contains("nonzero_exit"));

    assert_unpresented(&p, &correction.id);
    assert_eq!(p.request_state(&running.worker.id, asked.request_id.as_deref().unwrap()), RequestState::Working);
    no_automatic_continuation(&mut p, 1);

    let worker = &running.worker.id;
    let (_, other_request) = p.ask(&parent, "別件");
    p.store.take_in(&claim).unwrap();
    let (_, other) = reserve_send(&mut p, &claim, worker, &other_request, "別件だけ");
    assert_eq!(other.for_request.as_deref(), Some(other_request.as_str()));
    let (other, other_prompt) = begin_without_product(&mut p, &other);
    assert!(!other_prompt.contains(original));
    nonzero_exit(&mut p, &other);
    assert_unpresented(&p, &correction.id);
    no_automatic_continuation(&mut p, 2);

    let (send, continued) = reserve_send(&mut p, &claim, worker, &parent_request, "元の依頼を続けて");
    assert_eq!(continued.worker.id, *worker);
    assert_eq!(continued.for_request, running.for_request);
    let (continued, prompt) = begin_without_product(&mut p, &continued);
    assert_eq!(prompt.matches(original).count(), 1);
    assert!(prompt.contains(&format!("forwarded from correction event {}", source.id)));
    assert!(!prompt.contains("別件だけ"));
    let presented = p.store.event(&correction.id).unwrap().delivery.unwrap();
    assert!(presented.presented_at.is_some());

    let latest = "緑で作る\n  見出しだけ変える";
    let latest_source = correct(&mut p, &parent, &request_event, "change-after-resume", latest);
    let inputs = p.store.worker_inputs(&continued).unwrap();
    assert_eq!(inputs.len(), 1);
    let latest_event = &inputs[0].0;
    assert_unpresented(&p, latest_event);
    assert!(!prompt.contains(latest));
    let ended_again = nonzero_exit(&mut p, &continued);
    assert_unpresented(&p, latest_event);
    let duplicate = correct(&mut p, &parent, &request_event, "change-after-resume", latest);
    assert_eq!(duplicate.id, latest_source.id);
    no_automatic_continuation(&mut p, 3);

    p.store.take_in(&claim).unwrap();
    let replay = p.workers.call(&mut p.store, &claim, &send).unwrap();
    assert_eq!(replay["dispatch_id"], ended_again.id);
    assert_eq!(replay["state"], "failed");
    assert_unpresented(&p, latest_event);
    no_automatic_continuation(&mut p, 3);

    let (_, next) = reserve_send(&mut p, &claim, worker, &parent_request, "もう一度続きを");
    let (next, next_prompt) = begin_without_product(&mut p, &next);
    assert_eq!(next_prompt.matches(latest).count(), 1);
    assert!(!next_prompt.contains(original));
    nonzero_exit(&mut p, &next);
    no_automatic_continuation(&mut p, 4);
}

// 見届けるロックがまだ見つからず、終わりが分からない試行に訂正が届いたところまで進める。
fn correction_during_unknown_attempt(p: &mut Place) -> (Claim, String, Dispatch, Event) {
    let parent = p.parent.clone();
    let (request_event, request) = p.ask(&parent, "赤で作る");
    let claim = p.begin(&parent);
    let mut input = work();
    input["prompt"] = json!("赤で作る");
    let call = p.plan(&claim, "worker_start", input);
    assert!(p.store.begin_call(&claim, &call, "", "").unwrap());
    let order = order_of(&p.store, &claim, &call).unwrap();
    let (reserved, new) = p.reserve(&order).unwrap();
    assert!(new);
    let (running, prompt) = begin_without_product(p, &reserved);
    assert!(prompt.ends_with("赤で作る"));

    let original = "青で作る\n  画面だけ変える";
    let source = correct(p, &parent, &request_event, "change-before-exit", original);
    let inputs = p.store.worker_inputs(&running).unwrap();
    assert_eq!(inputs.len(), 1);
    let correction = p.store.event(&inputs[0].0).unwrap();
    assert_eq!(correction.reply_to.as_deref(), Some(source.id.as_str()));
    assert_eq!(correction.body, original);
    assert!(!prompt.contains(original));

    no_automatic_continuation(p, 1);
    assert_eq!(p.state(&running).0, DispatchState::Unknown);
    let settled = p.workers.settle(&mut p.store, &call).unwrap().unwrap();
    let reply: Value = serde_json::from_str(&settled).unwrap();
    assert_eq!((reply["dispatch_id"].as_str(), reply["state"].as_str()), (Some(running.id.as_str()), Some("unknown")));
    p.store.end_call(&call, Ok(&settled)).unwrap();
    p.store.save_results(&claim).unwrap();
    p.store.take_in(&claim).unwrap();
    let (same, new) = p.reserve(&order).unwrap();
    assert_eq!((same.id, same.state, new), (running.id.clone(), DispatchState::Unknown, false));
    assert!(!p.store.begin_dispatch_launch(&running.id).unwrap());
    let attempted_send = p.plan(&claim, "worker_send", json!({"worker_id": running.worker.id, "request_id": request, "prompt": "同じ依頼を続けて"}));
    let order = order_of(&p.store, &claim, &attempted_send).unwrap();
    assert_eq!(code(p.reserve(&order)), "busy");
    assert_unpresented(p, &correction.id);
    (claim, request, running, correction)
}

// 見届ける側が再び観測できれば、同じ試行に停止が届く。
fn exit_after_stop_requested(p: &mut Place, running: &Dispatch) {
    let folder = p.workers.folder(&running.id);
    fs::create_dir_all(&folder).unwrap();
    let _lock = process::hold(&folder.join("lock"), Duration::ZERO).unwrap().unwrap();
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(running).0, DispatchState::Stopping);
    let response = Response { conversation: Some("c1".into()), ..Response::default() };
    run::conclude(&mut p.store, running, &folder, &response, Some(23)).unwrap();
    let ended = p.store.dispatch(&running.id).unwrap();
    assert_eq!((ended.state, ended.exit_code), (DispatchState::Cancelled, Some(23)));
}

#[test]
fn manual_stop_crossing_nonzero_exit_is_not_released() {
    for before_exit in [true, false] {
        let mut p = Place::new();
        let (claim, request, running, correction) = correction_during_unknown_attempt(&mut p);
        let worker = &running.worker.id;
        if !before_exit {
            nonzero_exit(&mut p, &running);
        }
        assert_eq!(p.store.stop(&Principal::Human, worker).unwrap().state, AgentState::Stopped);
        if before_exit {
            exit_after_stop_requested(&mut p, &running);
        } else {
            assert_unpresented(&p, &correction.id);
        }

        p.store.take_in(&claim).unwrap();
        let send = p.plan(&claim, "worker_send", json!({"worker_id": worker, "request_id": request, "prompt": "元の依頼を続けて"}));
        let order = order_of(&p.store, &claim, &send).unwrap();
        assert_eq!(code(p.reserve(&order)), STOPPED);
        let caller = p.caller();
        let saved = save(&mut p.store, &caller, &order).unwrap();
        assert_eq!((saved["state"].as_str(), saved["applies"].as_str()), (Some("saved"), Some("waiting_resume")));
        no_automatic_continuation(&mut p, 1);
        assert_eq!(p.agent_state(&running), AgentState::Stopped);
        let state = if before_exit { RequestState::Cancelled } else { RequestState::Working };
        assert_eq!(p.request_state(worker, correction.request_id.as_deref().unwrap()), state);
        let delivery = p.store.event(&correction.id).unwrap().delivery.unwrap();
        assert!(delivery.presented_at.is_none() && delivery.received_at.is_none());
    }
}

#[test]
fn cancellation_crossing_nonzero_exit_is_not_released() {
    for before_exit in [true, false] {
        let mut p = Place::new();
        let (claim, request, running, correction) = correction_during_unknown_attempt(&mut p);
        if !before_exit {
            nonzero_exit(&mut p, &running);
            assert_unpresented(&p, &correction.id);
        }
        p.store.cancel(&Principal::Human, Channel::Tui, &request, "cancel-after-correction", "やめる").unwrap();
        if before_exit {
            exit_after_stop_requested(&mut p, &running);
        }

        p.store.take_in(&claim).unwrap();
        let send = p.plan(&claim, "worker_send", json!({
            "worker_id": running.worker.id, "request_id": request, "prompt": "元の依頼を続けて"
        }));
        assert_eq!(code(order_of(&p.store, &claim, &send)), "not_found");
        no_automatic_continuation(&mut p, 1);
        assert_eq!(p.request_state(&p.parent, &request), RequestState::Cancelled);
        assert_eq!(p.request_state(&running.worker.id, correction.request_id.as_deref().unwrap()), RequestState::Cancelled);
        let delivery = p.store.event(&correction.id).unwrap().delivery.unwrap();
        assert!(delivery.presented_at.is_none() && delivery.received_at.is_none());
    }
}

#[test]
fn explicit_send_launch_failure_after_nonzero_exit_is_not_retried() {
    let mut p = Place::new();
    let (claim, request, running, correction) = correction_during_unknown_attempt(&mut p);
    nonzero_exit(&mut p, &running);
    assert_unpresented(&p, &correction.id);
    no_automatic_continuation(&mut p, 1);

    p.store.take_in(&claim).unwrap();
    let worker = &running.worker.id;
    let (send, reserved) = reserve_send(&mut p, &claim, worker, &request, "元の依頼を続けて");
    assert_eq!(reserved.for_request, running.for_request);
    assert!(p.store.begin_dispatch_launch(&reserved.id).unwrap());
    let resumed = p.store.claim_dispatch(&reserved.id, std::process::id(), "").unwrap().unwrap();
    let (ids, texts): (Vec<_>, Vec<_>) = p.store.worker_inputs(&resumed).unwrap().into_iter().unzip();
    assert_eq!(ids, [correction.id.clone()]);
    assert_eq!(text::prompt(&resumed, false, &texts).matches(&correction.body).count(), 1);
    let mut launch_attempts = 0;
    let failed = run::begin(&mut p.store, &resumed, &ids, || {
        launch_attempts += 1;
        Err::<(), _>(Error::unavailable("product launch failed"))
    });
    assert_eq!((code(failed), launch_attempts), ("unavailable", 1));
    assert_unpresented(&p, &correction.id);
    let folder = p.workers.folder(&resumed.id);
    fs::create_dir_all(&folder).unwrap();
    let response = Response { error: Some("launch_failed".into()), ..Response::default() };
    run::conclude(&mut p.store, &resumed, &folder, &response, None).unwrap();
    assert_eq!(p.state(&resumed), (DispatchState::Failed, Some("launch_failed".into())));
    assert_eq!(p.store.dispatch(&resumed.id).unwrap().exit_code, None);
    assert_unpresented(&p, &correction.id);
    no_automatic_continuation(&mut p, 2);

    let settled = p.workers.settle(&mut p.store, &send).unwrap().unwrap();
    let reply: Value = serde_json::from_str(&settled).unwrap();
    assert_eq!((reply["dispatch_id"].as_str(), reply["state"].as_str()), (Some(resumed.id.as_str()), Some("failed")));
    assert!(!p.store.begin_dispatch_launch(&resumed.id).unwrap());
    let (_, next) = reserve_send(&mut p, &claim, worker, &request, "あらためて続けて");
    let (next, prompt) = begin_without_product(&mut p, &next);
    assert_eq!(prompt.matches(&correction.body).count(), 1);
    nonzero_exit(&mut p, &next);
    no_automatic_continuation(&mut p, 3);
}
