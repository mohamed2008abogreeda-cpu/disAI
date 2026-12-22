use async_trait::async_trait;
use jiff::Timestamp;
use scheduler::{
    parse_arabic_time, CreateReminderInput, DeliveryMode, ReminderDeliveryPort, ReminderService,
    SchedulerError,
};
use std::sync::Mutex;

#[derive(Default)]
struct FakeDelivery {
    fail_dm: bool,
    dms: Mutex<Vec<(String, String)>>,
    channels: Mutex<Vec<(String, String, String)>>,
}

#[async_trait]
impl ReminderDeliveryPort for FakeDelivery {
    async fn send_dm(&self, user_id: &str, content: &str) -> Result<(), String> {
        if self.fail_dm {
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
        self.channels.lock().unwrap().push((
            channel_id.to_owned(),
            target_user_id.to_owned(),
            content.to_owned(),
        ));
        Ok(())
    }
}

#[test]
fn parses_all_appendix_a2_expressions_across_three_timezones_and_dst() {
    // 2026-03-08 05:00:00Z = 2026-03-08 00:00 EST in America/New_York (DST spring-forward day!).
    // 08:00 local in New York on 2026-03-09 is EDT (UTC-4) => 12:00Z, NOT 13:00Z!
    let now: Timestamp = "2026-03-08T05:00:00Z".parse().unwrap();

    for tz in ["Africa/Cairo", "Asia/Riyadh", "America/New_York"] {
        let h1 = parse_arabic_time("ذكرني بعد ساعة", now, tz).unwrap();
        assert_eq!(h1.due_at_utc.as_second() - now.as_second(), 3600);

        let h_half = parse_arabic_time("بعد نص ساعة", now, tz).unwrap();
        assert_eq!(h_half.due_at_utc.as_second() - now.as_second(), 1800);

        let d3 = parse_arabic_time("بعد ٣ أيام", now, tz).unwrap();
        assert!(d3.due_at_utc > now);

        let tmr = parse_arabic_time("ذكرني بكرة الصبح الساعة ٨", now, tz).unwrap();
        assert!(tmr.due_at_utc > now);

        let fri = parse_arabic_time("كل جمعة العصر", now, tz).unwrap();
        assert_eq!(fri.rrule.as_deref(), Some("FREQ=WEEKLY;BYDAY=FR"));
        assert!(fri.due_at_utc > now);

        let eom = parse_arabic_time("آخر الشهر", now, tz).unwrap();
        assert!(eom.due_at_utc > now);
    }

    // Explicitly verify DST transition in America/New_York (EDT = UTC-4 after spring forward).
    let ny_tmr = parse_arabic_time("ذكرني بكرة الصبح الساعة ٨", now, "America/New_York").unwrap();
    assert_eq!(ny_tmr.due_at_utc.to_string(), "2026-03-09T12:00:00Z");

    // In Asia/Riyadh (UTC+3 year-round): now is 2026-03-08 08:00+03, tomorrow 08:00+03 = 05:00Z.
    let riyadh_tmr = parse_arabic_time("ذكرني بكرة الصبح الساعة ٨", now, "Asia/Riyadh").unwrap();
    assert_eq!(riyadh_tmr.due_at_utc.to_string(), "2026-03-09T05:00:00Z");
}

#[tokio::test]
async fn reminder_limits_third_party_dm_ban_fallback_and_misfire_note() {
    let now: Timestamp = "2026-03-08T10:00:00Z".parse().unwrap();
    let svc = ReminderService::new(2, 1);

    // Third-party DM is forbidden.
    let err = svc
        .create(CreateReminderInput {
            guild_id: "g1".to_owned(),
            channel_id: "c1".to_owned(),
            creator_user_id: "alice".to_owned(),
            target_user_id: "bob".to_owned(),
            message: "اجتماع".to_owned(),
            arabic_expression: "بعد ساعة".to_owned(),
            timezone: "Africa/Cairo".to_owned(),
            delivery: DeliveryMode::Dm,
            now_utc: now,
        })
        .unwrap_err();
    assert_eq!(err, SchedulerError::ThirdPartyDmForbidden);

    // Third-party channel reminder works once (daily cap = 1).
    let r1 = svc
        .create(CreateReminderInput {
            guild_id: "g1".to_owned(),
            channel_id: "c1".to_owned(),
            creator_user_id: "alice".to_owned(),
            target_user_id: "bob".to_owned(),
            message: "راجع التقرير".to_owned(),
            arabic_expression: "بعد ساعة".to_owned(),
            timezone: "Africa/Cairo".to_owned(),
            delivery: DeliveryMode::Channel,
            now_utc: now,
        })
        .unwrap();
    assert!(r1.active);

    // Second third-party reminder same day fails.
    assert!(matches!(
        svc.create(CreateReminderInput {
            guild_id: "g1".to_owned(),
            channel_id: "c1".to_owned(),
            creator_user_id: "alice".to_owned(),
            target_user_id: "charlie".to_owned(),
            message: "تذكير".to_owned(),
            arabic_expression: "بعد ساعة".to_owned(),
            timezone: "Africa/Cairo".to_owned(),
            delivery: DeliveryMode::Channel,
            now_utc: now,
        }),
        Err(SchedulerError::ThirdPartyDailyLimitReached(1, _))
    ));

    // Self DM reminder succeeds and falls back to channel when DM fails + misfire note.
    let _r2 = svc
        .create(CreateReminderInput {
            guild_id: "g1".to_owned(),
            channel_id: "c1".to_owned(),
            creator_user_id: "alice".to_owned(),
            target_user_id: "alice".to_owned(),
            message: "اشرب مياه".to_owned(),
            arabic_expression: "بعد نص ساعة".to_owned(),
            timezone: "Africa/Cairo".to_owned(),
            delivery: DeliveryMode::Dm,
            now_utc: now,
        })
        .unwrap();

    // Per-person active cap (2) blocks a 3rd reminder.
    assert!(matches!(
        svc.create(CreateReminderInput {
            guild_id: "g1".to_owned(),
            channel_id: "c1".to_owned(),
            creator_user_id: "alice".to_owned(),
            target_user_id: "alice".to_owned(),
            message: "ثالث".to_owned(),
            arabic_expression: "بعد ساعة".to_owned(),
            timezone: "Africa/Cairo".to_owned(),
            delivery: DeliveryMode::Dm,
            now_utc: now,
        }),
        Err(SchedulerError::PerPersonLimitReached(2, _))
    ));

    // Dispatch 45 minutes later (15m late for the 30m reminder).
    let later: Timestamp = "2026-03-08T10:45:00Z".parse().unwrap();
    let delivery = FakeDelivery {
        fail_dm: true,
        ..FakeDelivery::default()
    };
    let sent = svc.dispatch_due(later, &delivery).await.unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].delivered_via, "channel_fallback");
    assert!(sent[0].content.contains("late by 15m"));
    assert_eq!(delivery.channels.lock().unwrap().len(), 1);
}
