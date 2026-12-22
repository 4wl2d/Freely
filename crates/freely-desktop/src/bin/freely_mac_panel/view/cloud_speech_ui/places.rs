//! The countries behind the region codes of the large clouds. A code alone
//! does not say where a meeting's audio is processed.
use crate::view::text;
use freely_mac_host::protocol::MeetingLanguage;
use freely_storage::{
    AwsTranscribeRegion as Aws, AzureSpeechRegion as Azure, CloudSpeechRegion as Region,
    GoogleCloudSpeechRegion as Google, YandexSpeechKitRegion as Yandex,
};

pub(super) fn place(region: Region, language: MeetingLanguage) -> Option<&'static str> {
    let (english, russian) = match region {
        Region::AwsTranscribe(region) => match region {
            Aws::AfricaSouth1 => ("South Africa", "ЮАР"),
            Aws::AsiaPacificNortheast1 => ("Japan", "Япония"),
            Aws::AsiaPacificNortheast2 => ("South Korea", "Южная Корея"),
            Aws::AsiaPacificSouth1 => ("India", "Индия"),
            Aws::AsiaPacificSoutheast1 => ("Singapore", "Сингапур"),
            Aws::AsiaPacificSoutheast2 => ("Australia", "Австралия"),
            Aws::AsiaPacificSoutheast5 => ("Malaysia", "Малайзия"),
            Aws::AsiaPacificSoutheast7 => ("Thailand", "Таиланд"),
            Aws::CanadaCentral1 => ("Canada", "Канада"),
            Aws::EuropeCentral1 => ("Germany", "Германия"),
            Aws::EuropeCentral2 => ("Switzerland", "Швейцария"),
            Aws::EuropeWest1 => ("Ireland", "Ирландия"),
            Aws::EuropeWest2 => ("United Kingdom", "Великобритания"),
            Aws::MexicoCentral1 => ("Mexico", "Мексика"),
            Aws::SouthAmericaEast1 => ("Brazil", "Бразилия"),
            Aws::UsEast1 | Aws::UsEast2 | Aws::UsWest2 => ("United States", "США"),
            Aws::UsGovEast1 | Aws::UsGovWest1 => ("US government", "Госсектор США"),
        },
        Region::GoogleCloudSpeech(region) => match region {
            Google::Global => return None,
            Google::Us => ("United States", "США"),
            Google::Eu => ("European Union", "Европейский союз"),
            Google::AsiaSoutheast1 => ("Singapore", "Сингапур"),
        },
        Region::AzureSpeech(region) => match region {
            Azure::AustraliaEast => ("Australia", "Австралия"),
            Azure::BrazilSouth => ("Brazil", "Бразилия"),
            Azure::CanadaCentral => ("Canada", "Канада"),
            Azure::CentralIndia => ("India", "Индия"),
            Azure::FranceCentral => ("France", "Франция"),
            Azure::GermanyWestCentral => ("Germany", "Германия"),
            Azure::ItalyNorth => ("Italy", "Италия"),
            Azure::JapanEast | Azure::JapanWest => ("Japan", "Япония"),
            Azure::KoreaCentral => ("South Korea", "Южная Корея"),
            Azure::NorthEurope => ("Ireland", "Ирландия"),
            Azure::SoutheastAsia => ("Singapore", "Сингапур"),
            Azure::SwedenCentral => ("Sweden", "Швеция"),
            Azure::UkSouth => ("United Kingdom", "Великобритания"),
            Azure::WestEurope => ("Netherlands", "Нидерланды"),
            Azure::EastUs
            | Azure::EastUs2
            | Azure::NorthCentralUs
            | Azure::SouthCentralUs
            | Azure::WestUs
            | Azure::WestUs2
            | Azure::WestUs3 => ("United States", "США"),
        },
        Region::YandexSpeechKit(region) => match region {
            Yandex::Russia => ("Russia", "Россия"),
            Yandex::Kazakhstan => ("Kazakhstan", "Казахстан"),
        },
        // These are named by their place already.
        Region::Global
        | Region::UnitedStates
        | Region::EuropeanUnion
        | Region::India
        | Region::Singapore
        | Region::CustomEndpoint => return None,
    };
    Some(text(language, english, russian))
}
