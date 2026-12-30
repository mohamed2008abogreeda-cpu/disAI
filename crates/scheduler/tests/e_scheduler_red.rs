//! Task E Red tests: scheduler delivery state machine, bounded retries,
//! Arabic adjacent-unit time parsing, malformed expression errors, recurring
//! RRULE rescheduling, and DST spring-forward/fall-back determinism.

use async_trait::async_trait;
use jiff::{Timestamp, ToSpan};
use scheduler::{
    parse_arabic_time, CreateReminderInput, DeliveryMode, ReminderDeliveryPort, ReminderService,
    SchedulerError, TimeParseError,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Default)]
struct FakeDelivery {
    fail_dm: AtomicBool,
    fail_channel: AtomicBool,
    dms: Mutex<Vec<(String, String)>>,
    channels: Mutex<Vec<(String, String, String)>>,
}

impl FakeDelivery {
    fn set_fail_dm(&self, fail: bool) {
        self.fail_dm.store(fail, Ordering::SeqCst);
    }

    fn set_fail_channel(&self, fail: bool) {
        self.fail_channel.store(fail, Ordering::SeqCst);
    }

    fn channel_count(&self) -> usize {
        self.channels.lock().unwrap().len()
    }
}

#[async_trait]
impl ReminderDeliveryPort for FakeDelivery {
    async fn send_dm(&self, user_id: &str, content: &str) -> Result<(), String> {
        if self.fail_dm.load(Ordering::SeqCst) {
            return Err("DM closed".to_owned());
        }
        self.dms
            .lock()
            .unwrap()
            .push((user_id.to_owned(), content.to_owned()));
        Ok(())
    }

    async fn send_channel(
        &self,
        channel_id: &str,
        target_user_id: &str,
        content: &str,
    ) -> Result<(), String> {
        if self.fail_channel.load(Ordering::SeqCst) {
            return Err("channel send failed".to_owned());
        }
        self.channels.lock().unwrap().push((
            channel_id.to_owned(),
            target_user_id.to_owned(),
            content.to_owned(),
        ));
        Ok(())
    }
}

fn ts(iso: &str) -> Timestamp {
    iso.parse().unwrap()
}

fn plus_secs(base: Timestamp, secs: i64) -> Timestamp {
    base.checked_add(secs.seconds()).unwrap()
}

fn reminder_input(
    creator: &str,
    target: &str,
    message: &str,
    expr: &str,
    tz: &str,
    delivery: DeliveryMode,
    now_utc: Timestamp,
) -> CreateReminderInput {
    CreateReminderInput {
        guild_id: "g1".to_owned(),
        channel_id: "c1".to_owned(),
        creator_user_id: creator.to_owned(),
        target_user_id: target.to_owned(),
        message: message.to_owned(),
        arabic_expression: expr.to_owned(),
        timezone: tz.to_owned(),
        delivery,
        now_utc,
    }
}

#[tokio::test]
async fn channel_delivery_failure_is_not_reported_delivered_and_retries_until_succeeded() {
    let now = ts("2026-03-08T10:00:00Z");
    let svc = ReminderService::new(5, 2);
    let r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "راجع الخطة",
            "بعد نص ساعة",
            "Africa/Cairo",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();

    let delivery = FakeDelivery::default();
    delivery.set_fail_channel(true);

    let first = svc
        .dispatch_due(ts("2026-03-08T10:30:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        first.is_empty(),
        "failed channel send must not be reported as delivered"
    );
    assert_eq!(delivery.channel_count(), 0);

    delivery.set_fail_channel(false);
    let second = svc
        .dispatch_due(ts("2026-03-08T10:40:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(second.len(), 1, "failed reminder must retry once recovered");
    assert_eq!(second[0].reminder_id, r.id);
    assert_eq!(second[0].delivered_via, "channel");
    assert_eq!(delivery.channel_count(), 1);

    let third = svc
        .dispatch_due(ts("2026-03-08T10:50:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        third.is_empty(),
        "succeeded reminder must not be re-dispatched"
    );

    assert!(
        matches!(svc.cancel(&r.id, "alice"), Err(SchedulerError::NotFound(_))),
        "cancelling a succeeded reminder must be rejected"
    );
}

#[tokio::test]
async fn dm_and_channel_fallback_both_failing_stays_retryable_then_delivers_once() {
    let now = ts("2026-03-08T10:00:00Z");
    let svc = ReminderService::new(5, 2);
    let _r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "اشرب مياه",
            "بعد نص ساعة",
            "Africa/Cairo",
            DeliveryMode::Dm,
            now,
        ))
        .unwrap();

    let delivery = FakeDelivery::default();
    delivery.set_fail_dm(true);
    delivery.set_fail_channel(true);

    let first = svc
        .dispatch_due(ts("2026-03-08T10:30:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        first.is_empty(),
        "when both DM and channel fallback fail, nothing may be marked delivered"
    );
    assert_eq!(delivery.channel_count(), 0);

    delivery.set_fail_channel(false);
    let second = svc
        .dispatch_due(ts("2026-03-08T10:45:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].delivered_via, "channel_fallback");
    assert!(second[0].content.contains("late by 15m"));
    assert_eq!(delivery.channel_count(), 1);

    let third = svc
        .dispatch_due(ts("2026-03-08T11:00:00Z"), &delivery)
        .await
        .unwrap();
    assert!(third.is_empty());
}

#[tokio::test]
async fn repeated_delivery_failures_exhaust_retries_and_dead_letter() {
    let now = ts("2026-03-08T10:00:00Z");
    let svc = ReminderService::new(5, 2);
    let r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "تذكير متكرر الفشل",
            "بعد نص ساعة",
            "Africa/Cairo",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();

    let delivery = FakeDelivery::default();
    delivery.set_fail_channel(true);

    let first_due = ts("2026-03-08T10:30:00Z");
    for attempt in 0..10 {
        let tick = plus_secs(first_due, attempt * 7200);
        let sent = svc.dispatch_due(tick, &delivery).await.unwrap();
        assert!(
            sent.is_empty(),
            "attempt {attempt} failed and must not report delivery"
        );
    }

    delivery.set_fail_channel(false);
    let after_recovery = svc
        .dispatch_due(plus_secs(first_due, 10 * 7200), &delivery)
        .await
        .unwrap();
    assert!(
        after_recovery.is_empty(),
        "retries must be bounded and transition to dead-letter instead of retrying forever"
    );
    assert_eq!(delivery.channel_count(), 0);

    assert!(
        matches!(svc.cancel(&r.id, "alice"), Err(SchedulerError::NotFound(_))),
        "cancelling a dead-lettered reminder must be rejected"
    );
}

#[tokio::test]
async fn cancelled_reminder_cannot_be_cancelled_again_or_retried() {
    let now = ts("2026-03-08T10:00:00Z");
    let svc = ReminderService::new(5, 2);
    let r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "تذكير ملغى",
            "بعد نص ساعة",
            "Africa/Cairo",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();

    let delivery = FakeDelivery::default();
    delivery.set_fail_channel(true);

    let first = svc
        .dispatch_due(ts("2026-03-08T10:30:00Z"), &delivery)
        .await
        .unwrap();
    assert!(first.is_empty());

    assert!(
        matches!(svc.cancel(&r.id, "bob"), Err(SchedulerError::NotFound(_))),
        "non-creator must not cancel someone else's retry-scheduled reminder"
    );
    assert!(
        svc.cancel(&r.id, "alice").unwrap(),
        "creator must be able to cancel a retry-scheduled reminder"
    );
    assert!(
        matches!(svc.cancel(&r.id, "alice"), Err(SchedulerError::NotFound(_))),
        "cancelling an already cancelled reminder must be rejected"
    );

    delivery.set_fail_channel(false);
    let after_cancel = svc
        .dispatch_due(ts("2026-03-08T11:00:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        after_cancel.is_empty(),
        "cancelled reminder must never be retried or delivered"
    );
    assert_eq!(delivery.channel_count(), 0);
}

#[test]
fn parses_arabic_adjacent_compound_durations() {
    let now = ts("2026-03-08T10:00:00Z");
    let cases = [
        ("بعد ساعتين ونص", 9_000),
        ("بعد ساعتين ونصف", 9_000),
        ("ذكرني بعد ساعة ونص", 5_400),
        ("بعد ساعة وربع", 4_500),
        ("بعد ساعة و٣٠ دقيقة", 5_400),
        ("بعد ساعتين", 7_200),
        ("بعد ربع ساعة", 900),
        ("بعد ١٥ دقيقة", 900),
        ("بعد 3أيام", 3 * 86_400),
    ];

    for tz in ["Africa/Cairo", "Asia/Riyadh", "America/New_York"] {
        for (expr, expected_secs) in cases {
            let parsed = parse_arabic_time(expr, now, tz)
                .unwrap_or_else(|e| panic!("failed to parse '{expr}' in {tz}: {e}"));
            assert_eq!(parsed.rrule, None, "unexpected rrule for '{expr}'");
            assert_eq!(parsed.timezone, tz);
            if expr == "بعد 3أيام" {
                let reference = parse_arabic_time("بعد 3 أيام", now, tz).unwrap();
                assert_eq!(
                    parsed.due_at_utc, reference.due_at_utc,
                    "adjacent '{expr}' must match spaced form in {tz}"
                );
            } else {
                assert_eq!(
                    parsed.due_at_utc.as_second() - now.as_second(),
                    expected_secs,
                    "wrong offset for '{expr}' in {tz}"
                );
            }
        }
    }
}

#[test]
fn parses_daily_arabic_schedule_with_digits_and_period_modifiers() {
    let now = ts("2026-03-08T05:00:00Z");

    let riyadh_daily_9 = parse_arabic_time("كل يوم الساعة ٩ الصبح", now, "Asia/Riyadh").unwrap();
    assert_eq!(riyadh_daily_9.rrule.as_deref(), Some("FREQ=DAILY"));
    assert_eq!(riyadh_daily_9.timezone, "Asia/Riyadh");
    assert_eq!(riyadh_daily_9.due_at_utc, ts("2026-03-08T06:00:00Z"));

    // On 2026-03-08 in America/New_York (spring-forward day), 09:00 local is EDT (UTC-4).
    let ny_daily_9 = parse_arabic_time("كل يوم الساعة ٩ الصبح", now, "America/New_York").unwrap();
    assert_eq!(ny_daily_9.rrule.as_deref(), Some("FREQ=DAILY"));
    assert_eq!(ny_daily_9.due_at_utc, ts("2026-03-08T13:00:00Z"));

    // 07:00+03 has already passed at 08:00+03, so next occurrence must roll to tomorrow.
    let riyadh_daily_7 = parse_arabic_time("كل يوم الساعة ٧ الصبح", now, "Asia/Riyadh").unwrap();
    assert_eq!(riyadh_daily_7.rrule.as_deref(), Some("FREQ=DAILY"));
    assert_eq!(riyadh_daily_7.due_at_utc, ts("2026-03-09T04:00:00Z"));

    // PM modifier "العصر" must map hour 5 -> 17:00 local time, not 05:00 AM.
    let riyadh_tmr_asr = parse_arabic_time("بكرة الساعة ٥ العصر", now, "Asia/Riyadh").unwrap();
    assert_eq!(riyadh_tmr_asr.due_at_utc, ts("2026-03-09T14:00:00Z"));

    let riyadh_fri_asr = parse_arabic_time("كل جمعة الساعة ٥ العصر", now, "Asia/Riyadh").unwrap();
    assert_eq!(
        riyadh_fri_asr.rrule.as_deref(),
        Some("FREQ=WEEKLY;BYDAY=FR")
    );
    assert_eq!(riyadh_fri_asr.due_at_utc, ts("2026-03-13T14:00:00Z"));

    // Trailing Arabic punctuation glued to the hour digit must not fall back to default 08:00.
    let riyadh_comma = parse_arabic_time("بكرة الصبح الساعة ٧،", now, "Asia/Riyadh").unwrap();
    assert_eq!(riyadh_comma.due_at_utc, ts("2026-03-09T04:00:00Z"));
}

#[test]
fn malformed_arabic_time_expressions_return_typed_parse_error() {
    let now = ts("2026-03-08T10:00:00Z");

    assert!(matches!(
        parse_arabic_time("بعد ساعة", now, "Mars/Olympus_Mons"),
        Err(TimeParseError::InvalidTimezone(_))
    ));

    let bad_inputs = [
        "",
        "   ",
        "بعد",
        "ذكرني في وقت غير مفهوم",
        "بكرة الصبح الساعة ٢٥",
        "بكرة الساعة ٢٤",
        "كل جمعة الساعة ٩٩",
        "آخر الشهر الساعة ٣٠",
        "بعد ٠ أيام",
        "بعد -٣ أيام",
        "بعد 999999999 أيام",
    ];

    for bad in bad_inputs {
        match parse_arabic_time(bad, now, "Africa/Cairo") {
            Err(TimeParseError::Unrecognized(_)) => {}
            Err(other) => panic!("expected Unrecognized for '{bad}', got {other:?}"),
            Ok(parsed) => {
                panic!("expected parse error for malformed input '{bad}', got {parsed:?}");
            }
        }
    }
}

#[tokio::test]
async fn weekly_rrule_reschedules_and_can_be_cancelled() {
    let now = ts("2026-03-08T10:00:00Z");
    let svc = ReminderService::new(5, 2);
    let r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "اجتماع الجمعة",
            "كل جمعة العصر",
            "Asia/Riyadh",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();
    assert_eq!(r.rrule.as_deref(), Some("FREQ=WEEKLY;BYDAY=FR"));
    assert_eq!(r.due_at_unix, ts("2026-03-13T13:00:00Z").as_second());

    let delivery = FakeDelivery::default();

    let first = svc
        .dispatch_due(ts("2026-03-13T13:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);

    let sat = svc
        .dispatch_due(ts("2026-03-14T13:00:00Z"), &delivery)
        .await
        .unwrap();
    assert!(sat.is_empty());

    let before_second = svc
        .dispatch_due(ts("2026-03-20T12:59:59Z"), &delivery)
        .await
        .unwrap();
    assert!(before_second.is_empty());

    let second = svc
        .dispatch_due(ts("2026-03-20T13:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(second.len(), 1, "weekly RRULE must reschedule next Friday");

    let third = svc
        .dispatch_due(ts("2026-03-27T13:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(third.len(), 1, "weekly RRULE must keep rescheduling");

    assert!(svc.cancel(&r.id, "alice").unwrap());
    let fourth = svc
        .dispatch_due(ts("2026-04-03T13:00:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        fourth.is_empty(),
        "cancelled recurring reminder must stop firing"
    );
}

#[tokio::test]
async fn weekly_rrule_preserves_local_wall_clock_across_dst_spring_forward() {
    // America/New_York springs forward on 2026-03-08 (02:00 EST -> 03:00 EDT).
    let now = ts("2026-03-05T15:00:00Z");
    let svc = ReminderService::new(5, 2);
    let r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "مراجعة أسبوعية",
            "كل جمعة العصر",
            "America/New_York",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();
    assert_eq!(r.due_at_unix, ts("2026-03-06T21:00:00Z").as_second());

    let delivery = FakeDelivery::default();
    let first = svc
        .dispatch_due(ts("2026-03-06T21:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);

    // Next Friday 16:00 EDT is 2026-03-13T20:00:00Z (167h later, not 168h).
    let early = svc
        .dispatch_due(ts("2026-03-13T19:59:59Z"), &delivery)
        .await
        .unwrap();
    assert!(early.is_empty());

    let second = svc
        .dispatch_due(ts("2026-03-13T20:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(
        second.len(),
        1,
        "weekly RRULE must fire at 16:00 EDT after spring-forward"
    );
}

#[tokio::test]
async fn weekly_rrule_preserves_local_wall_clock_across_dst_fall_back() {
    // America/New_York falls back on 2026-11-01 (02:00 EDT -> 01:00 EST).
    let now = ts("2026-10-29T15:00:00Z");
    let svc = ReminderService::new(5, 2);
    let r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "مراجعة أسبوعية",
            "كل جمعة العصر",
            "America/New_York",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();
    assert_eq!(r.due_at_unix, ts("2026-10-30T20:00:00Z").as_second());

    let delivery = FakeDelivery::default();
    let first = svc
        .dispatch_due(ts("2026-10-30T20:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);

    // Next Friday 16:00 EST is 2026-11-06T21:00:00Z (169h later, not naive +168h).
    let too_early = svc
        .dispatch_due(ts("2026-11-06T20:00:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        too_early.is_empty(),
        "weekly RRULE must not drift one hour early after fall-back"
    );

    let second = svc
        .dispatch_due(ts("2026-11-06T21:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(
        second.len(),
        1,
        "weekly RRULE must fire at 16:00 EST after fall-back"
    );
}

#[tokio::test]
async fn daily_rrule_dst_spring_forward_gap_is_deterministic() {
    // Local 02:00 on 2026-03-08 does not exist in America/New_York.
    let now = ts("2026-03-07T12:00:00Z");
    let p1 = parse_arabic_time("كل يوم الساعة ٢ الصبح", now, "America/New_York").unwrap();
    let p2 = parse_arabic_time("كل يوم الساعة ٢ الصبح", now, "America/New_York").unwrap();
    assert_eq!(p1, p2);
    assert_eq!(p1.rrule.as_deref(), Some("FREQ=DAILY"));
    assert_eq!(p1.due_at_utc, ts("2026-03-08T07:00:00Z"));

    let svc = ReminderService::new(5, 2);
    let _r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "تذكير الفجر",
            "كل يوم الساعة ٢ الصبح",
            "America/New_York",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();

    let delivery = FakeDelivery::default();
    let first = svc
        .dispatch_due(ts("2026-03-08T07:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);

    // Next day must return to the anchored 02:00 EDT (06:00Z), not stay shifted at 03:00 EDT.
    let before_next = svc
        .dispatch_due(ts("2026-03-09T05:59:59Z"), &delivery)
        .await
        .unwrap();
    assert!(before_next.is_empty());

    let second = svc
        .dispatch_due(ts("2026-03-09T06:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(
        second.len(),
        1,
        "daily RRULE must resume anchored 02:00 EDT the day after the gap"
    );
}

#[tokio::test]
async fn daily_rrule_dst_fall_back_fold_is_deterministic_without_duplicate() {
    // Local 01:00 on 2026-11-01 occurs twice in America/New_York (05:00Z EDT and 06:00Z EST).
    let now = ts("2026-10-31T12:00:00Z");
    let p1 = parse_arabic_time("كل يوم الساعة ١ الصبح", now, "America/New_York").unwrap();
    let p2 = parse_arabic_time("كل يوم الساعة ١ الصبح", now, "America/New_York").unwrap();
    assert_eq!(p1, p2);
    assert_eq!(p1.rrule.as_deref(), Some("FREQ=DAILY"));
    assert_eq!(p1.due_at_utc, ts("2026-11-01T05:00:00Z"));

    let svc = ReminderService::new(5, 2);
    let _r = svc
        .create(reminder_input(
            "alice",
            "alice",
            "تذكير ليلي",
            "كل يوم الساعة ١ الصبح",
            "America/New_York",
            DeliveryMode::Channel,
            now,
        ))
        .unwrap();

    let delivery = FakeDelivery::default();
    let first = svc
        .dispatch_due(ts("2026-11-01T05:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);

    let duplicate = svc
        .dispatch_due(ts("2026-11-01T06:00:00Z"), &delivery)
        .await
        .unwrap();
    assert!(
        duplicate.is_empty(),
        "daily RRULE must not fire twice on fall-back day"
    );

    let next_day = svc
        .dispatch_due(ts("2026-11-02T06:00:00Z"), &delivery)
        .await
        .unwrap();
    assert_eq!(next_day.len(), 1);
}

#[test]
fn parse_arabic_time_is_deterministic_at_dst_gap_and_fold_boundaries() {
    // Spring-forward gap: 2026-03-07 02:30 EST -> +1 day lands on nonexistent 2026-03-08 02:30.
    let before_gap = ts("2026-03-07T07:30:00Z");
    let gap_a = parse_arabic_time("بعد 1 يوم", before_gap, "America/New_York").unwrap();
    let gap_b = parse_arabic_time("بعد 1 يوم", before_gap, "America/New_York").unwrap();
    assert_eq!(gap_a, gap_b);
    assert_eq!(gap_a.due_at_utc, ts("2026-03-08T07:30:00Z"));

    let gap_now = ts("2026-03-07T12:00:00Z");
    let tmr_gap = parse_arabic_time("بكرة الصبح الساعة ٢", gap_now, "America/New_York").unwrap();
    assert_eq!(tmr_gap.due_at_utc, ts("2026-03-08T07:00:00Z"));

    // Fall-back fold: 2026-10-31 01:30 EDT -> +1 day lands on ambiguous 2026-11-01 01:30.
    let before_fold = ts("2026-10-31T05:30:00Z");
    let fold_a = parse_arabic_time("بعد 1 يوم", before_fold, "America/New_York").unwrap();
    let fold_b = parse_arabic_time("بعد 1 يوم", before_fold, "America/New_York").unwrap();
    assert_eq!(fold_a, fold_b);
    assert_eq!(fold_a.due_at_utc, ts("2026-11-01T05:30:00Z"));

    let fold_now = ts("2026-10-31T12:00:00Z");
    let tmr_fold = parse_arabic_time("بكرة الصبح الساعة ١", fold_now, "America/New_York").unwrap();
    assert_eq!(tmr_fold.due_at_utc, ts("2026-11-01T05:00:00Z"));
}
