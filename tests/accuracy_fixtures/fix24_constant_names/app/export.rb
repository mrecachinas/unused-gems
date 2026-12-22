Zip::File.open("export.zip") { |zip| zip.add("a.txt", "a.txt") }
Aws.config.update(region: "eu-west-1")
Aws::SNS::Client.new.publish(message: OpenStruct.new(text: "done").text)
