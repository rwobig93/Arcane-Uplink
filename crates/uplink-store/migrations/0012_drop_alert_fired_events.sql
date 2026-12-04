-- The Alert raised event kind no longer exists; its rows duplicated the
-- retained alerts and would otherwise read as an unknown kind.
DELETE FROM events WHERE kind = 'alert_fired';
