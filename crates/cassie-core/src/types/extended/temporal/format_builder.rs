//! The date and time that the fields of a template name.
use super::{
    date2j, days_in_month, field_overflow, first_day_of_week, iso_week_to_julian, j2date, narrow,
    Builder, Fields, Parsed, TypeInputError, USECS_PER_SEC,
};

impl Builder {
    /// Refuses a template that names a date by its ISO week and by its month.
    pub(super) fn use_convention(&mut self, keyword: &str) -> Result<(), TypeInputError> {
        let iso = match keyword {
            "iyyy" | "iyy" | "iy" | "i" | "iw" | "iddd" | "id" => true,
            "y,yyy" | "yyyy" | "yyy" | "yy" | "y" | "month" | "mon" | "mm" | "rm" | "ddd"
            | "dd" | "d" | "ww" | "w" => false,
            _ => return Ok(()),
        };
        if *self.iso_convention.get_or_insert(iso) == iso {
            return Ok(());
        }
        Err(TypeInputError {
            sqlstate: "22007",
            message: "invalid combination of date conventions".to_owned(),
        })
    }

    /// The year of the fields, where 0 is 1 BC.
    fn astronomical_year(&self) -> Result<Option<i32>, TypeInputError> {
        let century = self
            .century
            .map(|century| i64::from(if self.bc { -century } else { century }));
        let year = match (self.year.or(self.iso_year).map(i64::from), century) {
            // The 21st century runs from 2001 to 2100, the 6th century BC from 600 BC to 501 BC.
            (Some(year), Some(century)) if self.short_year => match (year % 100, century < 0) {
                (0, false) => century * 100,
                (0, true) => century * 100 + 1,
                (year, false) => (century - 1) * 100 + year,
                (year, true) => (century + 1) * 100 - year + 1,
            },
            (Some(year), _) => {
                let year = if self.bc { -year } else { year };
                year + i64::from(year < 0)
            }
            (None, Some(century)) if century < 0 => century * 100 + 1,
            (None, Some(century)) => (century - 1) * 100 + 1,
            (None, None) => return Ok(None),
        };
        narrow(year).map(Some)
    }

    /// The year, month and day that the template names.
    fn date(&self) -> Result<(i32, i32, i32), TypeInputError> {
        if let Some(julian) = self.julian {
            return Ok(j2date(julian));
        }
        let year = self.astronomical_year()?.unwrap_or(0);
        if let Some(week) = self.iso_week {
            let day = self.iso_day.unwrap_or(1);
            return Ok(j2date(iso_week_to_julian(year, week) + i64::from(day) - 1));
        }
        if let Some(day) = self.iso_year_day {
            return Ok(j2date(iso_week_to_julian(year, 1) + i64::from(day) - 1));
        }
        let year_day = match self.week {
            Some(week) => Some(first_day_of_week(week)?),
            None => self.year_day,
        };
        let month_day = match self.month_week {
            Some(week) => Some(first_day_of_week(week)?),
            None => self.day,
        };
        // `PostgreSQL` takes a one for a field that the template does not have.
        let given = |field: Option<i32>| field.filter(|value| *value != 1);
        let (given_month, given_day) = (given(self.month), given(month_day));
        let Some(year_day) = year_day.filter(|_| given_month.is_none() || given_day.is_none())
        else {
            return Ok((year, self.month.unwrap_or(1), month_day.unwrap_or(1)));
        };
        let (found_year, month, day) = j2date(date2j(year, 1, 1) + i64::from(year_day) - 1);
        if found_year != year {
            return Err(field_overflow("date/time field value out of range"));
        }
        Ok((year, given_month.unwrap_or(month), given_day.unwrap_or(day)))
    }

    pub(super) fn finish(self) -> Result<Parsed, TypeInputError> {
        let mut fields = Fields::default();
        (fields.year, fields.month, fields.day) = self.date()?;
        if !(1..=12).contains(&fields.month) {
            return Err(field_overflow(format!(
                "date/time field value out of range: \"{}\"",
                fields.month
            )));
        }
        if fields.day < 1 || fields.day > days_in_month(fields.year, fields.month) {
            return Err(field_overflow("date/time field value out of range"));
        }
        let mut hour = self.hour;
        if self.twelve_hour || self.pm.is_some() {
            if !(1..=12).contains(&hour) {
                return Err(field_overflow(format!(
                    "hour \"{hour}\" is invalid for the 12-hour clock"
                )));
            }
            match self.pm {
                Some(true) if hour != 12 => hour += 12,
                // Without a meridian, PostgreSQL treats the 12-hour clock as AM.
                Some(false) | None if hour == 12 => hour = 0,
                _ => {}
            }
        }
        if !(0..24).contains(&hour)
            || !(0..60).contains(&self.minute)
            || !(0..60).contains(&self.second)
            || !(0..USECS_PER_SEC).contains(&self.micros)
        {
            return Err(field_overflow("date/time field value out of range"));
        }
        fields.hour = hour;
        fields.minute = self.minute;
        fields.second = self.second;
        fields.micros = self.micros;
        Ok(Parsed {
            fields,
            zone_east: self.zone.offset_east()?,
        })
    }
}
